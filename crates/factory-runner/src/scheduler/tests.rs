//! The scheduler on its own (BRUK-169): where a run goes from each step, and what it carries
//! there, without running any step.

use factory_workflows::definitions::{
    BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BrukCatalog, WorkflowNodeDef,
};

use super::*;
use crate::steps::step_outputs;

mod adapter;
#[path = "../workflow_behavior.rs"]
mod behavior;

/// The graph of the workflow `yaml` (its id `wf`), with the composites `composites` (by file
/// name).
fn compile(yaml: &str, composites: &[(&str, &str)]) -> WorkflowGraph {
    let dir = tempfile::TempDir::new().unwrap();
    let bruk = dir.path().join(BRUK_CONFIG_DIR);
    let workflows = bruk.join("workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    std::fs::write(workflows.join("wf.yaml"), yaml).unwrap();
    let composites_dir = bruk.join(BRUK_COMPOSITES_SUBDIR);
    std::fs::create_dir_all(&composites_dir).unwrap();
    for (name, raw) in composites {
        std::fs::write(composites_dir.join(format!("{name}.yaml")), raw).unwrap();
    }
    let catalog = BrukCatalog::load_for_project(dir.path());
    let workflow = catalog
        .resolve_workflow("wf")
        .cloned()
        .unwrap_or_else(|| panic!("the workflow loads: {:?}", catalog.load_diagnostics));
    let graph = WorkflowGraph::compile(&workflow, &catalog);
    assert_eq!(graph.refusal(), None);
    graph
}

/// What a run starts with: its inputs.
fn inputs(pairs: &[(&str, &str)]) -> TemplateContext {
    TemplateContext {
        inputs: pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        ..TemplateContext::default()
    }
}

/// Where `schedule` starts its one step: the step's path, and the run's position there.
fn at(schedule: &Schedule) -> (String, &RunPosition) {
    assert!(schedule.end.is_none(), "the run ended: {:?}", schedule.end);
    match schedule.start.as_slice() {
        [start] => (start.position.node.to_string(), &start.position),
        other => panic!("one step to start: {other:?}"),
    }
}

/// The path of the step `schedule` starts.
fn step(schedule: &Schedule) -> String {
    at(schedule).0
}

/// Where the run goes once the step `schedule` starts ran to its end, exiting with `exit_code` and
/// giving `output` (its stdout too).
fn done(graph: &WorkflowGraph, schedule: Schedule, exit_code: i32, output: &str) -> Schedule {
    let position = only_position(schedule);
    let id = position.node.id().unwrap().to_owned();
    let end = StepEnd::Done {
        capture: StepOutputCapture {
            exit_code,
            stdout: output.to_owned(),
            stderr: String::new(),
            output: output.to_owned(),
        },
        outputs: step_outputs(&id, exit_code, output, "", output),
    };
    advance(graph, position, end)
}

/// Where the run goes once the step `schedule` starts failed with `reason`.
fn failed(graph: &WorkflowGraph, schedule: Schedule, reason: &str) -> Schedule {
    let position = only_position(schedule);
    advance(
        graph,
        position,
        StepEnd::Failed(RunnerError::Process(reason.to_owned())),
    )
}

fn only_position(schedule: Schedule) -> RunPosition {
    at(&schedule);
    schedule.start.into_iter().next().unwrap().position
}

/// The loop attempts `schedule` begins on the way, as `<loop>#<attempt>`.
fn attempts(graph: &WorkflowGraph, schedule: &Schedule) -> Vec<String> {
    schedule
        .attempts
        .iter()
        .map(|start| format!("{}#{}", graph.region(start.region).path, start.attempt))
        .collect()
}

/// How `schedule` ends the run: `Ok(())`, or its error.
fn ending(schedule: &Schedule) -> Result<(), String> {
    assert!(
        schedule.start.is_empty(),
        "it goes on: {:?}",
        schedule.start
    );
    match schedule.end.as_ref().expect("the run ended") {
        Ending::Succeeded => Ok(()),
        Ending::Failed(error) | Ending::FailedAt(error, _) => Err(error.to_string()),
    }
}

/// The steps the run starts from `schedule` on, each running to its end with `exit_code` 0 and
/// its path as its output, until the run ends: their paths, and how it ends.
fn run_on(graph: &WorkflowGraph, mut schedule: Schedule) -> (Vec<String>, Result<(), String>) {
    let mut ran = Vec::new();
    while schedule.end.is_none() {
        let path = step(&schedule);
        ran.push(path.clone());
        schedule = done(graph, schedule, 0, &path);
    }
    (ran, ending(&schedule))
}

#[test]
fn a_run_goes_from_step_to_step_keeping_what_each_gave_to_its_end() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: build, name: Build, command: make }
  - { kind: approval_gate, id: review, name: Review, prompt: Ship it? }
  - { kind: shell_command, id: ship, name: Ship, command: make ship }
",
        &[],
    );
    let run = start(&graph, inputs(&[("prompt", "Fix it")]));
    assert_eq!(step(&run), "build");
    assert!(run.attempts.is_empty());
    let (_, position) = at(&run);
    assert_eq!(position.scopes.len(), 1);
    assert_eq!(position.scope().inputs["prompt"], "Fix it");

    let run = done(&graph, run, 0, "built");
    assert_eq!(step(&run), "review");
    assert_eq!(at(&run).1.scope().step_outputs["build.output"], "built");
    let run = done(&graph, run, 0, "Approved");
    assert_eq!(step(&run), "ship");
    assert_eq!(at(&run).1.scope().step_outputs["review.output"], "Approved");
    assert_eq!(ending(&done(&graph, run, 0, "shipped")), Ok(()));
}

#[test]
fn a_workflow_with_no_steps_ends_at_once() {
    let graph = compile("id: wf\nname: Wf\nsteps: []\n", &[]);
    assert_eq!(ending(&start(&graph, inputs(&[]))), Ok(()));
}

#[test]
fn a_step_that_fails_fails_the_run_with_its_error() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: build, name: Build, command: make }
  - { kind: shell_command, id: ship, name: Ship, command: make ship }
",
        &[],
    );
    let run = failed(&graph, start(&graph, inputs(&[])), "it broke");
    assert_eq!(
        ending(&run),
        Err("process execution failed: it broke".to_owned())
    );
    assert!(run.notices.is_empty());
}

/// A loop starts at its first attempt with nothing to wait for; each attempt that doesn't pass
/// begins another, with what the one before gave as `loop.previous`, until one passes and the run
/// goes on after the loop.
#[test]
fn a_loop_starts_another_attempt_until_one_passes_then_goes_on() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 3
    steps:
      - { kind: shell_command, id: patch, name: Patch, command: patch }
      - { kind: shell_command, id: test, name: Test, command: make test }
  - { kind: shell_command, id: after, name: After, command: echo after }
",
        &[],
    );
    let run = start(&graph, inputs(&[]));
    assert_eq!(step(&run), "fix/patch");
    assert!(run.attempts.is_empty(), "the first attempt doesn't wait");
    let (_, position) = at(&run);
    assert_eq!(position.scope().loop_attempt, Some(1));
    assert_eq!(position.loops.len(), 1);
    assert_eq!(position.loops[0].attempt, 1);

    let run = done(&graph, run, 0, "patched");
    assert_eq!(step(&run), "fix/test");
    assert_eq!(at(&run).1.loops[0].outputs["patch.status"], "ok");
    // The test fails: another attempt, with what this one gave.
    let run = done(&graph, run, 1, "1 failed");
    assert_eq!(step(&run), "fix/patch");
    assert_eq!(attempts(&graph, &run), ["fix#2"]);
    let (_, position) = at(&run);
    assert_eq!(position.loops[0].attempt, 2);
    assert!(position.loops[0].outputs.is_empty());
    assert_eq!(position.scope().loop_attempt, Some(2));
    assert_eq!(position.scope().loop_previous["test.exit_code"], "1");
    assert_eq!(position.scope().loop_previous["test.status"], "failed");
    assert_eq!(position.scope().loop_previous["test.output"], "1 failed");

    let run = done(&graph, run, 0, "patched again");
    let run = done(&graph, run, 0, "all passed");
    assert_eq!(step(&run), "after");
    assert!(run.attempts.is_empty());
    let (_, position) = at(&run);
    assert_eq!(position.loops, []);
    assert_eq!(position.scope().loop_attempt, None);
    assert!(position.scope().loop_previous.is_empty());
    assert_eq!(position.scope().step_outputs["test.output"], "all passed");
}

/// Exit conditions judge an attempt by what its steps gave, and a loop of a fixed count makes
/// every attempt and passes at its last.
#[test]
fn exit_conditions_and_fixed_counts_judge_a_loops_attempts() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: poll
    name: Poll
    max_attempts: 3
    exit_conditions:
      - { step: check, field: stdout, operator: contains, expected: ready }
    steps:
      - { kind: shell_command, id: check, name: Check, command: curl }
      - { kind: shell_command, id: note, name: Note, command: 'false' }
  - kind: loop
    id: thrice
    name: Thrice
    repeat: fixed_count
    max_attempts: 2
    steps:
      - { kind: shell_command, id: again, name: Again, command: 'true' }
",
        &[],
    );
    let run = start(&graph, inputs(&[]));
    let run = done(&graph, run, 0, "waiting");
    // The last step failing doesn't matter: the condition reads the check's output.
    let run = done(&graph, run, 1, "noted");
    assert_eq!(attempts(&graph, &run), ["poll#2"]);
    let run = done(&graph, run, 0, "ready now");
    let run = done(&graph, run, 1, "noted");
    assert_eq!(step(&run), "thrice/again");
    assert!(run.attempts.is_empty());

    // A fixed count goes on whatever its steps gave, until its last attempt.
    let run = done(&graph, run, 0, "ok");
    assert_eq!(step(&run), "thrice/again");
    assert_eq!(attempts(&graph, &run), ["thrice#2"]);
    assert_eq!(ending(&done(&graph, run, 1, "failed")), Ok(()));
}

/// A loop with `stop_conditions:` (BRUK-226): an attempt that fails with one of them holding
/// fails the loop at once and runs its `on_failure:`; one that passes still passes, whatever its
/// stop conditions say; and one that fails with none holding goes on to the next attempt.
#[test]
fn a_loops_stop_conditions_end_it_at_once_once_an_attempt_fails() {
    let workflow = |exit_and_stop: &str| {
        compile(
            &format!(
                "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 3
{exit_and_stop}    steps:
      - {{ kind: shell_command, id: test, name: Test, command: make test }}
    on_failure:
      steps:
        - {{ kind: comment_on_issue, id: report, name: Report failure, body: Gave up }}
  - {{ kind: shell_command, id: after, name: After, command: echo after }}
"
            ),
            &[],
        )
    };
    let graph = workflow(
        "    exit_conditions:
      - { step: test, field: exit_code, operator: equals, expected: '0' }
    stop_conditions:
      any:
        - { step: test, field: exit_code, operator: equals, expected: '127' }
        - { step: test, field: stdout, operator: contains, expected: fatal }
",
    );

    // Command not found: no second attempt, straight to the loop's on_failure.
    let run = done(&graph, start(&graph, inputs(&[])), 127, "make: not found");
    assert!(run.attempts.is_empty());
    assert_eq!(step(&run), "report");
    assert_eq!(
        run.notices,
        [
            "'Fix' failed, so its on_failure steps run. Loop 'Fix' stopped after attempt 1: \
             steps.test.exit_code = 127."
        ]
    );
    let (_, position) = at(&run);
    assert_eq!(position.loops, []);
    assert_eq!(position.scope().loop_attempt, None);
    assert_eq!(
        ending(&done(&graph, run, 0, "commented")),
        Err("loop 'Fix' stopped after attempt 1: steps.test.exit_code = 127".to_owned())
    );

    // Under `any`, the reason is the first condition that held.
    let run = done(&graph, start(&graph, inputs(&[])), 1, "fatal: broken");
    assert_eq!(step(&run), "report");
    assert_eq!(
        at(&run).1.failures[0].error,
        "loop 'Fix' stopped after attempt 1: steps.test.stdout ~ fatal"
    );

    // Neither holds: another attempt, and the stop is judged again on it.
    let run = done(&graph, start(&graph, inputs(&[])), 1, "1 failed");
    assert_eq!(attempts(&graph, &run), ["fix#2"]);
    assert_eq!(step(&run), "fix/test");
    let run = done(&graph, run, 127, "not found");
    assert_eq!(
        at(&run).1.failures[0].error,
        "loop 'Fix' stopped after attempt 2: steps.test.exit_code = 127"
    );

    // Exit conditions are judged first: an attempt that passes passes, though a stop holds.
    let run = done(&graph, start(&graph, inputs(&[])), 0, "fatal-ish but fine");
    assert_eq!(step(&run), "after");
    assert!(run.attempts.is_empty());
    assert_eq!(run_on(&graph, run), (vec!["after".to_owned()], Ok(())));

    // A stop holding at the last attempt says so, rather than that the loop ran out.
    let run = done(&graph, start(&graph, inputs(&[])), 1, "1 failed");
    let run = done(&graph, run, 1, "1 failed");
    let run = done(&graph, run, 127, "not found");
    assert_eq!(
        at(&run).1.failures[0].error,
        "loop 'Fix' stopped after attempt 3: steps.test.exit_code = 127"
    );

    // Under `all` (a list), every condition has to hold, and the reason names them all.
    let graph = workflow(
        "    stop_conditions:
      - { step: test, field: exit_code, operator: equals, expected: '127' }
      - { step: test, field: stdout, operator: contains, expected: fatal }
",
    );
    let run = done(&graph, start(&graph, inputs(&[])), 127, "not found");
    assert_eq!(attempts(&graph, &run), ["fix#2"]);
    let run = done(&graph, run, 127, "fatal: not found");
    assert_eq!(
        at(&run).1.failures[0].error,
        "loop 'Fix' stopped after attempt 2: steps.test.exit_code = 127 && \
         steps.test.stdout ~ fatal"
    );
}

/// A loop of a fixed count never runs out of attempts, but its stop conditions still fail it,
/// and its `on_failure:` runs (BRUK-226).
#[test]
fn a_fixed_count_loops_stop_conditions_reach_its_on_failure() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: thrice
    name: Thrice
    repeat: fixed_count
    max_attempts: 3
    stop_conditions:
      - { step: again, field: exit_code, operator: equals, expected: '127' }
    steps:
      - { kind: shell_command, id: again, name: Again, command: 'true' }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: report, name: Report failure, body: Gave up }
",
        &[],
    );
    let run = done(&graph, start(&graph, inputs(&[])), 1, "failed");
    assert_eq!(attempts(&graph, &run), ["thrice#2"]);
    let run = done(&graph, run, 127, "not found");
    assert_eq!(step(&run), "report");
    assert_eq!(
        ending(&done(&graph, run, 0, "commented")),
        Err("loop 'Thrice' stopped after attempt 2: steps.again.exit_code = 127".to_owned())
    );
}

/// What a person picked at a gate (BRUK-171) is one of the outputs a loop's exit conditions read:
/// the next attempt reads it as `loop.previous`, and the steps after the loop as
/// `steps.<gate>.choice`.
#[test]
fn a_loops_exit_conditions_read_what_was_picked_at_its_gate() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: rounds
    name: Rounds
    max_attempts: 3
    exit_conditions:
      - { step: decide, field: choice, operator: equals, expected: done }
    steps:
      - { kind: shell_command, id: work, name: Work, command: make }
      - kind: approval_gate
        id: decide
        name: Decide
        choices: [{ id: again, label: Again }, { id: done, label: Done }]
  - { kind: shell_command, id: after, name: After, command: echo after }
",
        &[],
    );
    fn picked(graph: &WorkflowGraph, schedule: Schedule, choice: &str) -> Schedule {
        let position = only_position(schedule);
        let mut outputs = step_outputs("decide", 0, "", "", "");
        outputs.insert("decide.choice".to_owned(), choice.to_owned());
        let end = StepEnd::Done {
            capture: StepOutputCapture::default(),
            outputs,
        };
        advance(graph, position, end)
    }
    let run = done(&graph, start(&graph, inputs(&[])), 0, "worked");
    assert_eq!(step(&run), "rounds/decide");
    let run = picked(&graph, run, "again");
    assert_eq!(attempts(&graph, &run), ["rounds#2"]);
    assert_eq!(step(&run), "rounds/work");
    assert_eq!(at(&run).1.scope().loop_previous["decide.choice"], "again");
    let run = done(&graph, run, 0, "worked");
    let run = picked(&graph, run, "done");
    assert_eq!(step(&run), "after");
    assert!(run.attempts.is_empty());
    assert_eq!(at(&run).1.scope().step_outputs["decide.choice"], "done");
}

/// The built-in Fix issue workflow's review (BRUK-172): once the fix passes its tests, the
/// implementer polishes it and a person reviews it. Request Changes fails the gate, so another
/// round starts, whose polish has the note in its prompt; Approve goes on to the pull request. Sent
/// back a third time, the review says so on the issue with the last note, and the run fails.
#[test]
fn the_fix_issue_workflows_review_sends_the_work_back_with_its_note_until_approved() {
    let catalog = BrukCatalog::builtin_only();
    let workflow = catalog.resolve_workflow("fix-issue").unwrap();
    let graph = WorkflowGraph::compile(workflow, &catalog);
    assert_eq!(graph.refusal(), None);

    /// Where the run goes once a person answered the gate `schedule` starts: Request Changes with
    /// `note`, or Approve.
    fn answered(graph: &WorkflowGraph, schedule: Schedule, sent_back: Option<&str>) -> Schedule {
        let position = only_position(schedule);
        let id = position.node.id().unwrap().to_owned();
        let (choice, exit_code, note) = match sent_back {
            Some(note) => ("request_changes", 1, note),
            None => ("approve", 0, ""),
        };
        let mut outputs = step_outputs(&id, exit_code, note, "", note);
        outputs.insert(format!("{id}.choice"), choice.to_owned());
        let end = StepEnd::Done {
            capture: StepOutputCapture {
                exit_code,
                stdout: note.to_owned(),
                stderr: String::new(),
                output: note.to_owned(),
            },
            outputs,
        };
        advance(graph, position, end)
    }
    /// What the step `schedule` starts says, as the run renders it there: an agent step's prompt,
    /// or a comment's body.
    fn rendered(graph: &WorkflowGraph, schedule: &Schedule) -> String {
        let (path, position) = at(schedule);
        let node = graph.node_at(&path.parse().unwrap()).unwrap();
        let text = match graph.node(node).step() {
            Some(WorkflowNodeDef::AgentTask(step)) => &step.prompt,
            Some(WorkflowNodeDef::CommentOnIssue(step)) => &step.body,
            other => panic!("an agent step or a comment: {other:?}"),
        };
        position.scope().render(text)
    }
    /// The run of the fix-issue workflow, at its first review.
    fn at_review(graph: &WorkflowGraph) -> Schedule {
        let run = start(
            graph,
            inputs(&[
                ("issue", "#7 App crashes on start"),
                ("test_command", "make test"),
                ("run.title", "Issue #7: App crashes on start"),
            ]),
        );
        let run = done(graph, run, 0, "The plan");
        assert_eq!(step(&run), "fix_loop/fix_loop/implement");
        let run = done(graph, run, 0, "Fixed");
        let run = done(graph, run, 0, "All passed");
        assert_eq!(step(&run), "review_loop/polish");
        let prompt = rendered(graph, &run);
        assert!(
            prompt.contains("run `make test`") && prompt.contains("The plan"),
            "{prompt}"
        );
        let run = done(graph, run, 0, "Polished");
        assert_eq!(step(&run), "review_loop/review_gate");
        run
    }

    let run = answered(&graph, at_review(&graph), Some("Rename the helper"));
    assert_eq!(attempts(&graph, &run), ["review_loop#2"]);
    assert_eq!(step(&run), "review_loop/polish");
    assert_eq!(
        at(&run).1.scope().loop_previous["review_gate.output"],
        "Rename the helper"
    );
    let prompt = rendered(&graph, &run);
    assert!(prompt.contains("Rename the helper"), "{prompt}");
    let run = done(&graph, run, 0, "Renamed");
    let run = answered(&graph, run, None);
    assert_eq!(step(&run), "open_pr");
    assert!(run.attempts.is_empty());
    assert_eq!(
        at(&run).1.scope().step_outputs["review_gate.choice"],
        "approve"
    );
    assert_eq!(
        ending(&done(&graph, run, 0, "https://example.test/pull/9")),
        Ok(())
    );

    // Sent back three times, the review is out of rounds.
    let mut run = at_review(&graph);
    for round in 1..=3 {
        run = answered(&graph, run, Some(&format!("Not yet ({round})")));
        if round < 3 {
            run = done(&graph, run, 0, "Polished again");
        }
    }
    assert_eq!(step(&run), "report_review");
    let body = rendered(&graph, &run);
    assert!(body.contains("Not yet (3)"), "{body}");
    assert_eq!(
        ending(&done(&graph, run, 0, "Commented")),
        Err("loop 'Review until approved' exhausted 3 attempts".to_owned())
    );
}

/// A loop out of attempts fails (BRUK-170): its `on_failure:` steps run, saying why in the
/// transcript, and then the run fails with the loop's reason (`then: fail`) or goes on after it
/// (`then: continue`); with none, the run fails at once.
#[test]
fn a_loop_out_of_attempts_runs_its_on_failure_steps_then_fails_or_goes_on() {
    let workflow = |handler: &str| {
        compile(
            &format!(
                "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 2
    steps:
      - {{ kind: shell_command, id: test, name: Test, command: make test }}
{handler}  - {{ kind: shell_command, id: after, name: After, command: echo after }}
"
            ),
            &[],
        )
    };
    let out_of_attempts = |graph: &WorkflowGraph| {
        let run = done(graph, start(graph, inputs(&[])), 1, "failed");
        done(graph, run, 1, "failed again")
    };
    let handler = |then: &str| {
        format!(
            "    on_failure:
      steps:
        - {{ kind: comment_on_issue, id: report, name: Report failure, body: Gave up }}
{then}"
        )
    };

    let graph = workflow("");
    assert_eq!(
        ending(&out_of_attempts(&graph)),
        Err("process execution failed: loop 'Fix' exhausted 2 attempts".to_owned())
    );

    let graph = workflow(&handler(""));
    let run = out_of_attempts(&graph);
    assert_eq!(step(&run), "report");
    assert_eq!(
        run.notices,
        ["'Fix' failed, so its on_failure steps run. Loop 'Fix' exhausted 2 attempts."]
    );
    // The handler's steps are beside the loop, out of it, with the failure they handle.
    let (_, position) = at(&run);
    assert_eq!(position.loops, []);
    assert_eq!(position.scope().loop_attempt, None);
    assert_eq!(
        position.failures,
        [HandledFailure {
            step: "Fix".to_owned(),
            error: "loop 'Fix' exhausted 2 attempts".to_owned(),
            retry: None,
        }]
    );
    assert_eq!(position.scope().step_outputs["test.output"], "failed again");
    let ended = done(&graph, run, 0, "commented");
    assert_eq!(
        ending(&ended),
        Err("loop 'Fix' exhausted 2 attempts".to_owned())
    );
    assert!(matches!(
        ended.end,
        Some(Ending::Failed(RunnerError::Handled(_)))
    ));

    let graph = workflow(&handler("      then: continue\n"));
    let run = done(&graph, out_of_attempts(&graph), 0, "commented");
    assert_eq!(step(&run), "after");
    assert_eq!(at(&run).1.failures, []);
    assert_eq!(run_on(&graph, run), (vec!["after".to_owned()], Ok(())));
}

/// A step's own `on_failure:` runs once it fails, with the failure in the run's position while
/// its steps run; then the run goes on after the step (`then: continue`) or fails with its error
/// (`then: fail`, as with no `then:`). A step that succeeds never runs its handler.
#[test]
fn a_steps_on_failure_runs_once_it_fails_then_goes_on_or_fails() {
    let workflow = |then: &str| {
        compile(
            &format!(
                "id: wf
name: Wf
steps:
  - kind: shell_command
    id: build
    name: Build
    command: make
    on_failure:
      steps:
        - {{ kind: comment_on_issue, id: tell, name: Tell, body: \"{{{{ steps.build.stderr }}}}\" }}
        - {{ kind: shell_command, id: tidy, name: Tidy, command: make clean }}
{then}  - {{ kind: shell_command, id: ship, name: Ship, command: make ship }}
"
            ),
            &[],
        )
    };

    let graph = workflow("      then: continue\n");
    assert_eq!(
        run_on(&graph, start(&graph, inputs(&[]))),
        (vec!["build".to_owned(), "ship".to_owned()], Ok(()))
    );
    let run = failed(&graph, start(&graph, inputs(&[])), "it broke");
    assert_eq!(step(&run), "tell");
    assert_eq!(
        run.notices,
        ["'Build' failed, so its on_failure steps run. It broke."]
    );
    // Its on_failure steps read that it failed, and why.
    let outputs = &at(&run).1.scope().step_outputs;
    assert_eq!(outputs["build.exit_code"], "1");
    assert_eq!(
        outputs["build.stderr"],
        "process execution failed: it broke"
    );
    assert_eq!(
        at(&run).1.failures,
        [HandledFailure {
            step: "Build".to_owned(),
            error: "it broke".to_owned(),
            retry: None,
        }]
    );
    let run = done(&graph, run, 0, "told");
    assert_eq!(step(&run), "tidy");
    assert_eq!(at(&run).1.failures.len(), 1);
    let run = done(&graph, run, 0, "tidied");
    assert_eq!(step(&run), "ship");
    assert_eq!(at(&run).1.failures, []);
    assert!(run.notices.is_empty());
    assert_eq!(at(&run).1.scope().step_outputs["tidy.output"], "tidied");

    for then in ["      then: fail\n", ""] {
        let graph = workflow(then);
        let run = failed(&graph, start(&graph, inputs(&[])), "it broke");
        assert_eq!(
            run_on(&graph, run),
            (
                vec!["tell".to_owned(), "tidy".to_owned()],
                Err("it broke".to_owned())
            ),
            "{then:?}"
        );
    }
}

fn failing_handler() -> WorkflowGraph {
    compile(
        "id: wf
name: Wf
steps:
  - kind: composite
    id: review
    name: Review
    uses: pair
    on_failure:
      steps:
        - { kind: comment_on_issue, id: tell, name: Tell, body: Review failed }
  - { kind: shell_command, id: ship, name: Ship, command: make ship }
",
        &[(
            "pair",
            "id: pair
name: Pair
steps:
  - kind: shell_command
    id: look
    name: Look
    command: look
    on_failure:
      steps:
        - { kind: shell_command, id: note, name: Note, command: note }
      then: continue
  - { kind: shell_command, id: check, name: Check, command: check }
",
        )],
    )
}

/// A handler step that fails goes on outwards, past its own handler, and the run's error names
/// both failures (BRUK-170).
#[test]
fn a_failing_handler_step_goes_on_outwards_and_the_error_names_both_failures() {
    let graph = failing_handler();
    // The look step's handler takes its failure; its own step failing goes to the composite's.
    let run = failed(&graph, start(&graph, inputs(&[])), "look broke");
    assert_eq!(step(&run), "review/note");
    let run = failed(&graph, run, "note broke");
    assert_eq!(step(&run), "tell");
    assert_eq!(
        run.notices,
        [
            "'Review' failed, so its on_failure steps run. Look broke; then its on_failure step \
          'Note' failed too: note broke."
        ]
    );
    // The composite's handler is beside it, in the workflow's own scope.
    assert_eq!(at(&run).1.scopes.len(), 1);
    assert_eq!(at(&run).1.failures.len(), 1);
    let run = failed(&graph, run, "the tracker is down");
    assert_eq!(
        ending(&run),
        Err(
            "look broke; then its on_failure step 'Note' failed too: note broke; then its \
             on_failure step 'Tell' failed too: the tracker is down"
                .to_owned()
        )
    );

    // A failure in the composite with no handler of its own goes to the composite's, and the
    // composite's steps after it don't run.
    let run = done(&graph, start(&graph, inputs(&[])), 0, "looked");
    assert_eq!(step(&run), "review/check");
    let run = failed(&graph, run, "check broke");
    assert_eq!(step(&run), "tell");
    assert_eq!(
        at(&run).1.failures,
        [HandledFailure {
            step: "Review".to_owned(),
            error: "check broke".to_owned(),
            retry: None,
        }]
    );
    assert_eq!(
        run_on(&graph, run),
        (vec!["tell".to_owned()], Err("check broke".to_owned()))
    );
}

/// A step that can run again fails with where the run was as it started, its run-view row
/// included (BRUK-250). Its handler keeps that place while its steps run, and once it goes on with
/// `then: fail` the run ends there, whichever of its steps failed after it. Going on from there runs
/// the step again: done, the run goes on past it without its handler; failed again, its handler's
/// steps run again. A handler that goes on with `then: continue`, or a loop's attempt that goes on
/// past it, drops it.
#[test]
fn a_step_that_can_run_again_ends_a_failed_run_where_it_started() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: build, name: Build, command: make }
  - kind: shell_command
    id: pr
    name: Open PR
    command: gh pr create
    on_failure:
      steps:
        - { kind: comment_on_issue, id: tell, name: Tell, body: Opening the PR failed }
",
        &[],
    );
    let commit_failed = || StepEnd::Retryable {
        error: RunnerError::Process("git commit: pre-commit hook failed".to_owned()),
        row: 1,
    };
    let run = done(&graph, start(&graph, inputs(&[])), 0, "built");
    let started = RunPosition {
        step_index: Some(1),
        ..at(&run).1.clone()
    };
    let run = advance(&graph, only_position(run), commit_failed());
    assert_eq!(step(&run), "tell");
    assert_eq!(at(&run).1.failures[0].retry.as_deref(), Some(&started));
    let ended = done(&graph, run, 0, "told");
    assert_eq!(
        ending(&ended),
        Err("git commit: pre-commit hook failed".to_owned())
    );
    let Some(Ending::FailedAt(_, retry)) = ended.end else {
        panic!("the run ends where the step started: {:?}", ended.end);
    };
    assert_eq!(*retry, started);

    // Going on from there runs the step again, in its row, and past it once it's done.
    let again = resume(&graph, vec![(*retry).clone()]).unwrap();
    assert_eq!(step(&again), "pr");
    assert_eq!(at(&again).1.step_index, Some(1));
    assert_eq!(at(&again).1.scope().step_outputs["build.output"], "built");
    assert_eq!(run_on(&graph, again), (vec!["pr".to_owned()], Ok(())));
    // Failed again, its handler runs again, and a handler step that fails ends the run where the
    // step started too.
    let again = resume(&graph, vec![(*retry).clone()]).unwrap();
    let again = advance(&graph, only_position(again), commit_failed());
    assert_eq!(step(&again), "tell");
    let ended = failed(&graph, again, "the tracker is down");
    let Some(Ending::FailedAt(_, retry)) = ended.end else {
        panic!("the run ends where the step started: {:?}", ended.end);
    };
    assert_eq!(*retry, started);

    // A handler that goes on drops it.
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: shell_command
    id: build
    name: Build
    command: make
    on_failure:
      steps:
        - { kind: comment_on_issue, id: tell, name: Tell, body: Build failed }
      then: continue
  - { kind: fail, id: stop, name: Stop, message: Never }
",
        &[],
    );
    let run = start(&graph, inputs(&[]));
    let run = advance(
        &graph,
        only_position(run),
        StepEnd::Retryable {
            error: RunnerError::Process("make failed".to_owned()),
            row: 0,
        },
    );
    let run = done(&graph, run, 0, "told");
    assert_eq!(step(&run), "stop");
    assert_eq!(at(&run).1.failures, []);
    let ended = failed(&graph, run, "Never");
    assert!(matches!(ended.end, Some(Ending::Failed(_))));

    // So does a loop's attempt that goes on past it: a loop out of attempts fails as itself.
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 1
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
",
        &[],
    );
    let run = start(&graph, inputs(&[]));
    let ended = advance(
        &graph,
        only_position(run),
        StepEnd::Retryable {
            error: RunnerError::Process("make test failed".to_owned()),
            row: 0,
        },
    );
    assert_eq!(
        ending(&ended),
        Err("process execution failed: loop 'Fix' exhausted 1 attempts".to_owned())
    );
    assert!(matches!(ended.end, Some(Ending::Failed(_))));
}

/// A `fail` step fails with its message, which goes to the nearest handler as any failure does
/// (BRUK-170).
#[test]
fn a_fail_step_fails_with_its_message_to_the_nearest_handler() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: fail
    id: stop
    name: Stop
    message: Not today
    on_failure:
      steps:
        - { kind: comment_on_issue, id: tell, name: Tell, body: Stopped }
      then: continue
  - { kind: fail, id: give_up, name: Give up, message: Never }
  - { kind: shell_command, id: never, name: Never, command: \"true\" }
",
        &[],
    );
    let run = start(&graph, inputs(&[]));
    assert_eq!(step(&run), "stop");
    let run = advance(
        &graph,
        only_position(run),
        StepEnd::Failed(RunnerError::Fail("Not today".to_owned())),
    );
    assert_eq!(step(&run), "tell");
    assert_eq!(
        run.notices,
        ["'Stop' failed, so its on_failure steps run. Not today."]
    );
    let run = done(&graph, run, 0, "told");
    assert_eq!(step(&run), "give_up");
    let run = advance(
        &graph,
        only_position(run),
        StepEnd::Failed(RunnerError::Fail("Never".to_owned())),
    );
    assert_eq!(ending(&run), Err("Never".to_owned()));
    assert!(matches!(
        run.end,
        Some(Ending::Failed(RunnerError::Fail(_)))
    ));
}

/// In a loop's attempt a failed step doesn't stop the attempt, and a failure in a block within it
/// ends that block (BRUK-170): the attempt goes on, saying so, for the loop to judge. Directly in
/// the loop, a handler runs and the attempt goes on whatever its `then:` says.
#[test]
fn in_a_loop_a_failure_ends_its_block_and_the_attempt_goes_on() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 2
    exit_conditions:
      - { step: test, field: exit_code, operator: equals, expected: \"0\" }
    steps:
      - { kind: composite, id: review, name: Review, uses: pair }
      - kind: shell_command
        id: lint
        name: Lint
        command: lint
        on_failure:
          steps:
            - { kind: shell_command, id: tidy, name: Tidy, command: tidy }
          then: fail
      - { kind: shell_command, id: test, name: Test, command: make test }
  - { kind: shell_command, id: after, name: After, command: echo after }
",
        &[(
            "pair",
            "id: pair
name: Pair
steps:
  - { kind: shell_command, id: look, name: Look, command: look }
  - { kind: shell_command, id: check, name: Check, command: check }
",
        )],
    );
    // The composite's first step fails: the composite ends there, a failed step of the attempt.
    let run = failed(&graph, start(&graph, inputs(&[])), "look broke");
    assert_eq!(step(&run), "fix/lint");
    assert_eq!(
        run.notices,
        ["'Review' failed, and the attempt goes on: loop 'Fix' judges it. Look broke."]
    );
    let (_, position) = at(&run);
    assert_eq!(position.scopes.len(), 1);
    assert_eq!(position.loops[0].outputs["review.status"], "failed");
    assert_eq!(position.loops[0].outputs["review.stderr"], "look broke");

    // Lint ends with a non-zero exit code: its handler runs, and the attempt goes on.
    let run = done(&graph, run, 2, "lint errors");
    assert_eq!(step(&run), "fix/tidy");
    assert_eq!(
        run.notices,
        ["'Lint' failed, so its on_failure steps run. Step 'Lint' failed with exit code 2."]
    );
    let run = done(&graph, run, 0, "tidied");
    assert_eq!(step(&run), "fix/test");
    assert!(run.notices.is_empty());
    assert_eq!(at(&run).1.failures, []);

    // The test passes: the loop judges the attempt by it, and goes on after it.
    let run = done(&graph, run, 0, "passed");
    assert_eq!(step(&run), "after");

    // A step that failed outright goes on in the attempt too, and fails the attempt.
    let run = done(&graph, start(&graph, inputs(&[])), 0, "looked");
    let run = done(&graph, run, 0, "checked");
    let run = done(&graph, run, 0, "linted");
    let run = failed(&graph, run, "no tests ran");
    assert_eq!(attempts(&graph, &run), ["fix#2"]);
    assert_eq!(step(&run), "fix/review/look");
    assert_eq!(
        run.notices,
        ["'Test' failed, and the attempt goes on: loop 'Fix' judges it. No tests ran."]
    );
}

/// An `on_failure:` with no steps and `then: continue` goes on after what failed at once, saying
/// so.
#[test]
fn an_on_failure_with_no_steps_goes_on_at_once() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: shell_command
    id: build
    name: Build
    command: make
    on_failure: { then: continue }
  - { kind: shell_command, id: ship, name: Ship, command: make ship }
",
        &[],
    );
    let run = failed(&graph, start(&graph, inputs(&[])), "it broke");
    assert_eq!(step(&run), "ship");
    assert_eq!(
        run.notices,
        ["'Build' failed, and the run goes on after it, as its on_failure says. It broke."]
    );
}

/// A composite's steps render in a scope of their own, with its inputs as its step gives them,
/// its defaults and what the steps before it gave; coming out, it gives the scope around it its
/// outputs. Directly in a loop, it is one of the attempt's steps, under its id.
#[test]
fn a_composites_steps_render_in_a_scope_of_their_own_and_give_back_its_outputs() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: plan, name: Plan, command: plan }
  - kind: loop
    id: rounds
    name: Rounds
    max_attempts: 2
    exit_conditions:
      - { step: review, field: stdout, operator: contains, expected: impossible }
    steps:
      - kind: composite
        id: review
        name: Review
        uses: look
        with: { topic: '{{ steps.plan.output }} (round {{ loop.attempt }})' }
",
        &[(
            "look",
            "id: look
name: Look
inputs:
  topic: { type: string }
  tone: { type: string, default: kind }
outputs:
  verdict: '{{ steps.read.output }} about {{ inputs.topic }}'
steps:
  - { kind: shell_command, id: read, name: Read, command: read }
",
        )],
    );
    let run = done(&graph, start(&graph, inputs(&[])), 0, "the plan");
    assert_eq!(step(&run), "rounds/review/read");
    let (_, position) = at(&run);
    assert_eq!(position.scopes.len(), 2);
    let scope = position.scope();
    assert_eq!(scope.inputs["topic"], "the plan (round 1)");
    assert_eq!(scope.inputs["tone"], "kind");
    assert_eq!(scope.step_outputs["plan.output"], "the plan");
    // The composite's steps aren't the loop's.
    assert_eq!(scope.loop_attempt, None);
    assert_eq!(position.scopes[0].loop_attempt, Some(1));

    let run = done(&graph, run, 0, "fine");
    assert_eq!(step(&run), "rounds/review/read");
    assert_eq!(attempts(&graph, &run), ["rounds#2"]);
    let (_, position) = at(&run);
    assert_eq!(position.scope().inputs["topic"], "the plan (round 2)");
    let outer = &position.scopes[0];
    assert_eq!(
        outer.step_outputs["review.verdict"],
        "fine about the plan (round 1)"
    );
    assert_eq!(
        outer.step_outputs["review.output"],
        "fine about the plan (round 1)"
    );
    assert!(!outer.step_outputs.contains_key("read.output"));
    assert_eq!(
        outer.loop_previous["review.output"],
        "fine about the plan (round 1)"
    );
    assert_eq!(outer.loop_previous["review.status"], "ok");
}

/// A held run goes on from the positions it saved, at the step it stopped at, unless its workflow
/// no longer has that step in the blocks it stopped in, or it saved none.
#[test]
fn a_held_run_goes_on_from_its_positions_while_its_workflow_still_has_them() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: build, name: Build, command: make }
  - kind: loop
    id: fix
    name: Fix
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
",
        &[],
    );
    let run = done(&graph, start(&graph, inputs(&[])), 0, "built");
    let saved = only_position(run);
    assert_eq!(saved.node.to_string(), "fix/test");

    let resumed = resume(&graph, vec![saved.clone()]).unwrap();
    assert_eq!(at(&resumed), ("fix/test".to_owned(), &saved));
    assert!(resumed.attempts.is_empty());
    let run = done(&graph, resumed, 0, "passed");
    assert_eq!(ending(&run), Ok(()));

    let gone = RunPosition {
        node: "fix/lint".parse().unwrap(),
        ..saved.clone()
    };
    assert_eq!(
        resume(&graph, vec![gone]).unwrap_err(),
        "it stopped at 'fix/lint', a step its workflow no longer has"
    );
    let moved = RunPosition {
        node: "build".parse().unwrap(),
        ..saved
    };
    assert_eq!(
        resume(&graph, vec![moved]).unwrap_err(),
        "it stopped at 'build', which its workflow now has in other blocks"
    );
    assert_eq!(
        resume(&graph, Vec::new()).unwrap_err(),
        "the Bruk that held it saved where it stopped in a way this one can't read"
    );
}

/// A run held in an `on_failure:` handler saved the failure it handles, and goes on from there
/// with it (BRUK-170); one saved without it is in other blocks.
#[test]
fn a_run_held_in_a_handler_goes_on_with_the_failure_it_handles() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: shell_command
    id: build
    name: Build
    command: make
    on_failure:
      steps:
        - { kind: agent_task, id: explain, name: Explain, prompt: Why? }
  - { kind: shell_command, id: ship, name: Ship, command: make ship }
",
        &[],
    );
    let run = failed(&graph, start(&graph, inputs(&[])), "it broke");
    let saved = only_position(run);
    assert_eq!(saved.node.to_string(), "explain");
    let resumed = resume(&graph, vec![saved.clone()]).unwrap();
    assert_eq!(at(&resumed).1, &saved);
    assert_eq!(
        run_on(&graph, resumed),
        (vec!["explain".to_owned()], Err("it broke".to_owned()))
    );

    let forgot = RunPosition {
        failures: Vec::new(),
        ..saved
    };
    assert_eq!(
        resume(&graph, vec![forgot]).unwrap_err(),
        "it stopped at 'explain', which its workflow now has in other blocks"
    );
}

/// The workflow the branch tests run: a branch on what `size` gave, with two cases and an
/// `else:` (BRUK-173).
fn branching() -> WorkflowGraph {
    compile(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: size, name: Size, command: wc }
  - kind: branch
    id: route
    name: Route
    cases:
      - id: big
        when:
          - { step: size, field: stdout, operator: contains, expected: big }
        steps:
          - { kind: shell_command, id: split, name: Split, command: split }
          - { kind: shell_command, id: merge, name: Merge, command: merge }
      - when:
          any:
            - { step: size, field: stdout, operator: contains, expected: small }
            - { step: size, field: status, operator: equals, expected: failed }
        steps:
          - { kind: shell_command, id: tidy, name: Tidy, command: tidy }
    else:
      - { kind: shell_command, id: note, name: Note, command: note }
  - { kind: shell_command, id: after, name: After, command: echo after }
",
        &[],
    )
}

/// The steps `schedule` skips on the way, by path, each with its branch's.
fn skipped(graph: &WorkflowGraph, schedule: &Schedule) -> Vec<(String, String)> {
    schedule
        .skipped
        .iter()
        .map(|skip| {
            (
                graph.node(skip.node).path.to_string(),
                graph.region(skip.branch).path.to_string(),
            )
        })
        .collect()
}

/// The paths of the steps `schedule` skips on the way.
fn skipped_steps(graph: &WorkflowGraph, schedule: &Schedule) -> Vec<String> {
    skipped(graph, schedule)
        .into_iter()
        .map(|(step, _)| step)
        .collect()
}

/// A branch runs the first of its cases that holds, though a later one holds too, skipping the
/// steps of the others, and gives the case's id as `steps.<branch>.case` (BRUK-173).
#[test]
fn a_branch_runs_the_first_case_that_holds_and_skips_the_others() {
    let graph = branching();
    let run = done(&graph, start(&graph, inputs(&[])), 0, "big and small");
    assert_eq!(step(&run), "route/split");
    assert_eq!(
        skipped(&graph, &run),
        [
            ("route/tidy".to_owned(), "route".to_owned()),
            ("route/note".to_owned(), "route".to_owned()),
        ]
    );
    assert_eq!(at(&run).1.scope().step_outputs["route.case"], "big");
    let (ran, end) = run_on(&graph, run);
    assert_eq!(ran, ["route/split", "route/merge", "after"]);
    assert_eq!(end, Ok(()));
}

/// A case without an id is `case-<n>`; one of its conditions holding is enough with `any:`, and a
/// step's `status` is read from its exit code.
#[test]
fn a_case_with_any_takes_one_condition_holding_and_is_named_by_its_place() {
    let graph = branching();
    let run = done(&graph, start(&graph, inputs(&[])), 1, "huge");
    assert_eq!(step(&run), "route/tidy");
    assert_eq!(at(&run).1.scope().step_outputs["route.case"], "case-2");
    assert_eq!(
        skipped_steps(&graph, &run),
        ["route/split", "route/merge", "route/note"]
    );
    let (ran, end) = run_on(&graph, run);
    assert_eq!(ran, ["route/tidy", "after"]);
    assert_eq!(end, Ok(()));
}

/// When no case holds, the branch runs its `else:`, and gives `else`.
#[test]
fn a_branch_runs_its_else_when_no_case_holds() {
    let graph = branching();
    let run = done(&graph, start(&graph, inputs(&[])), 0, "medium");
    assert_eq!(step(&run), "route/note");
    assert_eq!(at(&run).1.scope().step_outputs["route.case"], "else");
    assert_eq!(
        skipped_steps(&graph, &run),
        ["route/split", "route/merge", "route/tidy"]
    );
    let (ran, end) = run_on(&graph, run);
    assert_eq!(ran, ["route/note", "after"]);
    assert_eq!(end, Ok(()));
}

/// With no case holding and no `else:`, the run goes on after the branch, which gives nothing,
/// and every step in it is skipped; a case with no steps goes on after it at once.
#[test]
fn with_no_case_holding_and_no_else_the_run_goes_on_after_the_branch() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: size, name: Size, command: wc }
  - kind: branch
    id: route
    name: Route
    cases:
      - id: big
        when:
          - { step: size, field: stdout, operator: contains, expected: big }
        steps:
          - { kind: shell_command, id: split, name: Split, command: split }
      - id: empty
        when:
          - { step: size, field: stdout, operator: equals, expected: '' }
  - { kind: shell_command, id: after, name: After, command: echo after }
",
        &[],
    );
    let run = done(&graph, start(&graph, inputs(&[])), 0, "small");
    assert_eq!(step(&run), "after");
    assert_eq!(at(&run).1.scope().step_outputs["route.case"], "");
    assert_eq!(skipped_steps(&graph, &run), ["route/split"]);

    let run = done(&graph, start(&graph, inputs(&[])), 0, "");
    assert_eq!(step(&run), "after");
    assert_eq!(at(&run).1.scope().step_outputs["route.case"], "empty");
}

/// A failure in a case fails the branch: directly in a loop, the attempt goes on after it, naming
/// the branch, and the loop's exit conditions read what the case's steps gave and the case it
/// took (BRUK-173).
#[test]
fn in_a_loop_a_branchs_steps_and_case_are_the_attempts() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 3
    exit_conditions:
      - { step: route, field: case, operator: equals, expected: passed }
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
      - kind: branch
        id: route
        name: Route
        cases:
          - id: failed
            when:
              - { step: test, field: status, operator: equals, expected: failed }
            steps:
              - { kind: shell_command, id: patch, name: Patch, command: patch }
              - { kind: shell_command, id: retest, name: Retest, command: make test }
          - id: passed
      - { kind: shell_command, id: note, name: Note, command: note }
  - { kind: shell_command, id: after, name: After, command: echo after }
",
        &[],
    );
    let run = start(&graph, inputs(&[]));
    let run = done(&graph, run, 1, "1 failed");
    assert_eq!(step(&run), "fix/route/patch");
    assert_eq!(at(&run).1.loops[0].outputs["route.case"], "failed");
    // The patch fails: the branch fails, and the attempt goes on after it.
    let run = failed(&graph, run, "no patch");
    assert_eq!(step(&run), "fix/note");
    assert_eq!(run.notices.len(), 1, "{:?}", run.notices);
    assert!(
        run.notices[0]
            .starts_with("'Route' failed, and the attempt goes on: loop 'Fix' judges it."),
        "{}",
        run.notices[0]
    );
    let run = done(&graph, run, 0, "noted");
    assert_eq!(attempts(&graph, &run), ["fix#2"]);
    assert_eq!(at(&run).1.scope().loop_previous["route.case"], "failed");

    // The tests pass: the empty case, which passes the attempt.
    let run = done(&graph, run, 0, "all passed");
    assert_eq!(step(&run), "fix/note");
    assert_eq!(
        skipped(&graph, &run),
        [
            ("fix/route/patch".to_owned(), "fix/route".to_owned()),
            ("fix/route/retest".to_owned(), "fix/route".to_owned()),
        ]
    );
    let run = done(&graph, run, 0, "noted");
    assert_eq!(step(&run), "after");
    assert!(run.attempts.is_empty());
}

/// A module step's own outputs are among what a branch's conditions read.
#[test]
fn a_branchs_conditions_read_a_steps_own_outputs() {
    let mut outputs = step_outputs("size", 0, "", "", "");
    outputs.insert("size.verdict".to_owned(), "big".to_owned());
    let mut cond = ConditionDef {
        step: "size".to_owned(),
        field: factory_types::ExitField::Named("verdict".to_owned()),
        operator: ExitOperator::Equals,
        expected: "big".to_owned(),
    };
    assert!(condition_holds(&cond, &outputs));
    cond.expected = "small".to_owned();
    assert!(!condition_holds(&cond, &outputs));
}

// Parallel blocks (BRUK-175).

/// A run of a graph with parallel blocks as the runner keeps it: the steps waiting to start, those
/// running, the lanes that ended, and what the scheduler said.
struct Lanes<'g> {
    graph: &'g WorkflowGraph,
    waiting: Vec<Start>,
    running: Vec<Start>,
    ended: Vec<RunPosition>,
    end: Option<Result<(), String>>,
    /// The steps the runner was told to stop, by path.
    stop: Vec<String>,
    skipped: Vec<String>,
    /// Earliest next start after the requested wait, in seconds on the fake clock.
    ready_at: u64,
    notices: Vec<String>,
    /// What brings the changes of each block's kept lanes in as it joins (BRUK-176): by default,
    /// nothing changed.
    merge: Box<Merge<'g>>,
    /// The lanes each block that joined kept, by id, in the order they joined.
    kept: Vec<Vec<String>>,
    /// The joins the run is held at, as their lanes' changes conflicted.
    held: Vec<RunPosition>,
    /// The joins the run came back to once their `on_merge_conflict:` steps were done (BRUK-177),
    /// for the runner to check.
    checked: Vec<RunPosition>,
    /// The joins the run came back to once their `pick:` steps were done (BRUK-178), with the
    /// lane they named, for the runner to bring in.
    picked: Vec<Picked>,
}

impl<'g> Lanes<'g> {
    fn new(graph: &'g WorkflowGraph) -> Self {
        Self::from_schedule(graph, start(graph, inputs(&[])))
    }

    fn from_schedule(graph: &'g WorkflowGraph, schedule: Schedule) -> Self {
        let mut lanes = Self {
            graph,
            waiting: Vec::new(),
            running: Vec::new(),
            ended: Vec::new(),
            end: None,
            stop: Vec::new(),
            skipped: Vec::new(),
            ready_at: 0,
            notices: Vec::new(),
            merge: Box::new(|_, _, _| LaneMerge::default()),
            kept: Vec::new(),
            held: Vec::new(),
            checked: Vec::new(),
            picked: Vec::new(),
        };
        lanes.take(schedule);
        lanes
    }

    fn record(&mut self, schedule: &Schedule) {
        self.skipped.extend(skipped_steps(self.graph, schedule));
        for start in &schedule.attempts {
            let RegionKind::Loop { def, .. } = &self.graph.region(start.region).kind else {
                panic!("expected a loop attempt");
            };
            self.ready_at += def.wait_between.seconds();
        }
    }

    /// Takes where the run goes on, as the runner does, and settles its parallel blocks.
    fn take(&mut self, schedule: Schedule) {
        self.record(&schedule);
        let Schedule {
            start,
            ended,
            end,
            notices,
            checked,
            picked,
            ..
        } = schedule;
        self.end_with(end);
        self.notices.extend(notices);
        self.waiting.extend(start);
        self.ended.extend(ended);
        self.checked.extend(checked);
        self.picked.extend(picked);
        self.settle();
    }

    fn end_with(&mut self, end: Option<Ending>) {
        if let Some(end) = end {
            assert!(self.end.is_none(), "the run ended twice");
            self.end = Some(match end {
                Ending::Succeeded => Ok(()),
                Ending::Failed(error) | Ending::FailedAt(error, _) => Err(error.to_string()),
            });
        }
    }

    fn settle(&mut self) {
        let running: Vec<NodeId> = self.running.iter().map(|start| start.node).collect();
        let graph = self.graph;
        let kept = &mut self.kept;
        let merge = &mut self.merge;
        let settled = settle(
            graph,
            &mut self.ended,
            &mut self.waiting,
            &running,
            &mut |block, lanes, keeps| {
                let def = graph.parallel_def(block).unwrap();
                kept.push(
                    keeps
                        .iter()
                        .map(|&lane| def.lanes[lane].id.clone())
                        .collect(),
                );
                merge(block, lanes, keeps)
            },
        );
        for node in settled.stop {
            self.stop.push(self.graph.node(node).path.to_string());
        }
        for joined in settled.joined {
            self.record(&joined);
            assert!(joined.start.is_empty() && joined.ended.is_empty());
            self.notices.extend(joined.notices);
            self.end_with(joined.end);
            self.checked.extend(joined.checked);
            self.picked.extend(joined.picked);
        }
        self.held.extend(settled.held);
    }

    /// Starts every step waiting to start: their paths, in the order they start.
    fn start_all(&mut self) -> Vec<String> {
        let started: Vec<String> = self
            .waiting
            .iter()
            .map(|start| start.position.node.to_string())
            .collect();
        self.running.append(&mut self.waiting);
        started
    }

    /// The steps waiting to start, by path.
    fn waiting(&self) -> Vec<String> {
        self.waiting
            .iter()
            .map(|start| start.position.node.to_string())
            .collect()
    }

    /// The running step at `path` ends as `end` says.
    fn end_step(&mut self, path: &str, end: StepEnd) {
        let at = self
            .running
            .iter()
            .position(|start| start.position.node.to_string() == path)
            .unwrap_or_else(|| panic!("{path} runs"));
        let Start { node, position } = self.running.remove(at);
        if in_stopped_lane(self.graph, &self.ended, node) {
            self.settle();
            return;
        }
        self.take(advance(self.graph, position, end));
    }

    /// The running step at `path` runs to its end, giving `output`.
    fn done(&mut self, path: &str, output: &str) {
        let id = path.rsplit('/').next().unwrap();
        self.end_step(
            path,
            StepEnd::Done {
                capture: StepOutputCapture {
                    exit_code: 0,
                    stdout: output.to_owned(),
                    stderr: String::new(),
                    output: output.to_owned(),
                },
                outputs: step_outputs(id, 0, output, "", output),
            },
        );
    }

    /// The running step at `path` fails with `reason`.
    fn fail(&mut self, path: &str, reason: &str) {
        self.end_step(
            path,
            StepEnd::Failed(RunnerError::Process(reason.to_owned())),
        );
    }

    /// What the step waiting to start at `path` renders `<key>` with.
    fn reads(&self, path: &str, key: &str) -> String {
        let start = self
            .waiting
            .iter()
            .find(|start| start.position.node.to_string() == path)
            .unwrap_or_else(|| panic!("{path} waits to start"));
        start
            .position
            .scope()
            .step_outputs
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    /// The lanes that ended, as `<block>:<lane>=<status>`.
    fn ended(&self) -> Vec<String> {
        self.ended
            .iter()
            .map(|position| {
                let end = position.lane_end.as_ref().unwrap();
                format!("{}:{}={}", position.node, end.lane, end.status.as_str())
            })
            .collect()
    }
}

/// A workflow whose parallel block `checks` (`block`, its settings) has the lanes `lint` (one
/// step) and `test` (two), and `ship` after it.
fn checks(block: &str) -> String {
    format!(
        "id: wf
name: Wf
steps:
  - {{ kind: shell_command, id: build, name: Build, command: make }}
  - kind: parallel
    id: checks
    name: Checks
{block}
    lanes:
      - id: lint
        steps:
          - {{ kind: shell_command, id: lint, name: Lint, command: lint, writes: false }}
      - id: test
        steps:
          - {{ kind: shell_command, id: unit, name: Unit, command: unit, writes: false }}
          - {{ kind: shell_command, id: e2e, name: E2e, command: e2e, writes: false }}
  - {{ kind: shell_command, id: ship, name: Ship, command: ship }}
"
    )
}

/// A parallel block's fork starts the first step of every lane, in the order the block lists them.
/// A lane that is done waits at the join; once every lane is, the run goes on after the block,
/// reading what every lane's steps gave and what the block gives.
#[test]
fn a_parallel_block_runs_its_lanes_at_once_and_goes_on_once_all_are_done() {
    let graph = compile(&checks(""), &[]);
    let mut run = Lanes::new(&graph);
    assert_eq!(run.start_all(), ["build"]);
    run.done("build", "built");
    assert_eq!(run.start_all(), ["checks/lint/lint", "checks/test/unit"]);

    run.done("checks/lint/lint", "lint clean");
    assert_eq!(run.ended(), ["checks:lint=ok"]);
    assert!(run.waiting.is_empty());
    run.done("checks/test/unit", "12 passed");
    assert_eq!(run.waiting(), ["checks/test/e2e"]);
    assert_eq!(run.start_all(), ["checks/test/e2e"]);
    run.done("checks/test/e2e", "3 passed\nall green");

    assert!(run.ended.is_empty());
    assert_eq!(run.waiting(), ["ship"]);
    assert_eq!(run.reads("ship", "build.output"), "built");
    assert_eq!(run.reads("ship", "lint.output"), "lint clean");
    assert_eq!(run.reads("ship", "e2e.output"), "3 passed\nall green");
    assert_eq!(run.reads("ship", "checks.status"), "ok");
    assert_eq!(run.reads("ship", "checks.lanes.lint.status"), "ok");
    assert_eq!(
        run.reads("ship", "checks.lanes.test.output"),
        "3 passed\nall green"
    );
    assert_eq!(
        run.reads("ship", "checks.lanes.test.changes"),
        "no files changed"
    );
    assert_eq!(run.reads("ship", "checks.lanes.test.diff"), "");
    assert_eq!(
        run.reads("ship", "checks.lanes"),
        "lint: ok, no files changed\n  lint clean\ntest: ok, no files changed\n  3 passed\n  all green"
    );
    assert_eq!(run.kept, [["lint", "test"]]);
    run.start_all();
    run.done("ship", "shipped");
    assert_eq!(run.end, Some(Ok(())));
    assert!(run.stop.is_empty());
}

/// Under `join: all` a lane that fails stops the others at once (`on_lane_failure: cancel`, the
/// default): their steps waiting to start don't, and their running steps are stopped. Once none
/// runs, the block fails.
#[test]
fn a_failing_lane_stops_the_others_and_fails_the_block() {
    let graph = compile(&checks(""), &[]);
    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.fail("checks/lint/lint", "2 problems");
    assert_eq!(run.stop, ["checks/test/unit"]);
    assert_eq!(run.end, None);
    // Stopped, the step's end is done with: its lane is stopped, and the block fails.
    run.done("checks/test/unit", "12 passed");
    assert!(run.waiting.is_empty());
    assert_eq!(
        run.end,
        Some(Err(
            "lane 'lint' of parallel block 'Checks' failed: 2 problems".to_owned()
        ))
    );

    // A lane's step waiting to start doesn't, once another lane failed.
    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.done("checks/test/unit", "12 passed");
    assert_eq!(run.waiting(), ["checks/test/e2e"]);
    run.fail("checks/lint/lint", "2 problems");
    assert!(run.waiting.is_empty());
    assert!(run.stop.is_empty());
    assert!(run.end.as_ref().is_some_and(Result::is_err));
    // A block that fails brings no lane's changes in (BRUK-176).
    assert_eq!(run.kept, [Vec::<String>::new()]);
}

/// With `on_lane_failure: wait` the other lanes finish first; the block fails all the same, and
/// its `on_failure:` steps read how each lane ended.
#[test]
fn with_wait_the_other_lanes_finish_before_the_block_fails() {
    let graph = compile(
        &checks(
            "    on_lane_failure: wait
    on_failure:
      steps:
        - { kind: shell_command, id: report, name: Report, command: report }",
        ),
        &[],
    );
    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.fail("checks/lint/lint", "2 problems");
    assert!(run.stop.is_empty());
    run.done("checks/test/unit", "12 passed");
    run.start_all();
    run.done("checks/test/e2e", "3 passed");
    assert_eq!(run.end, None);
    assert_eq!(run.waiting(), ["report"]);
    assert_eq!(run.reads("report", "checks.status"), "failed");
    assert_eq!(run.reads("report", "checks.lanes.lint.status"), "failed");
    assert_eq!(run.reads("report", "checks.lanes.test.status"), "ok");
    assert_eq!(
        run.reads("report", "checks.lanes"),
        "lint: failed, no files changed: 2 problems\ntest: ok, no files changed\n  3 passed"
    );
    assert!(
        run.notices
            .iter()
            .any(|notice| notice
                .contains("ane 'lint' of parallel block 'Checks' failed: 2 problems")),
        "{:?}",
        run.notices
    );
}

/// Under `join: first` the first lane to succeed stops the others, and the block goes on; it
/// fails only once every lane has failed.
#[test]
fn under_first_the_first_lane_to_succeed_wins() {
    let graph = compile(&checks("    join: first"), &[]);
    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.done("checks/test/unit", "12 passed");
    run.start_all();
    run.done("checks/lint/lint", "lint clean");
    assert_eq!(run.stop, ["checks/test/e2e"]);
    run.fail("checks/test/e2e", "stopped by Bruk");
    assert_eq!(run.waiting(), ["ship"]);
    assert_eq!(run.reads("ship", "checks.status"), "ok");
    assert_eq!(run.reads("ship", "checks.lanes.test.status"), "stopped");
    assert_eq!(
        run.reads("ship", "checks.lanes"),
        "lint: ok, no files changed\n  lint clean\ntest: stopped, no files changed"
    );
    // Only the winner's changes come in (BRUK-176).
    assert_eq!(run.kept, [["lint"]]);

    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.fail("checks/lint/lint", "2 problems");
    assert!(run.stop.is_empty());
    run.fail("checks/test/unit", "1 failed");
    assert_eq!(
        run.end,
        Some(Err(
            "every lane of parallel block 'Checks' failed: 'lint': 2 problems; 'test': 1 failed"
                .to_owned()
        ))
    );
}

#[test]
fn a_stopped_position_has_no_copy_of_the_settled_block() {
    let graph = compile(&checks("    join: first"), &[]);
    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "");
    run.start_all();
    let copy = factory_workflows::run_hold::LaneCopy {
        block: "checks".parse().unwrap(),
        lane: "lint".to_owned(),
        dir: "lane-checks-lint".into(),
        start: "tree".to_owned(),
        checked_out: false,
        links: Vec::new(),
    };
    run.running[0].position.copies.push(copy.clone());
    run.merge = Box::new(move |_, lanes, _| {
        let [winner, stopped] = lanes else {
            panic!("two lanes")
        };
        assert_eq!(winner.copies, std::slice::from_ref(&copy));
        assert_eq!(
            stopped.lane_end.as_ref().unwrap().status,
            LaneStatus::Stopped
        );
        assert!(stopped.copies.is_empty());
        LaneMerge::default()
    });
    run.done("checks/lint/lint", "");
    run.fail("checks/test/unit", "stopped");
    assert_eq!(run.waiting(), ["ship"]);
}

/// What the lanes of a block changed (BRUK-176), as the runner's merge says: the first lane
/// changed `a.ts`, the other nothing.
fn changed_a_file() -> LaneMerge {
    LaneMerge {
        changes: vec![
            "1 file changed (+1 \u{2212}0): a.ts".to_owned(),
            "no files changed".to_owned(),
        ],
        diffs: vec!["diff --git a/a.ts b/a.ts\n".to_owned(), String::new()],
        conflict: None,
        error: None,
    }
}

/// Runs the block of [`checks`] to its join, every lane succeeding.
fn run_to_the_join(run: &mut Lanes<'_>) {
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.done("checks/lint/lint", "lint clean");
    run.done("checks/test/unit", "12 passed");
    run.start_all();
    run.done("checks/test/e2e", "3 passed");
}

/// What a block's lanes changed shows in what it gives (BRUK-176): each lane's `changes` and
/// `diff`, and its line in `lanes`.
#[test]
fn what_a_blocks_lanes_changed_shows_in_what_it_gives() {
    let graph = compile(&checks(""), &[]);
    let mut run = Lanes::new(&graph);
    run.merge = Box::new(|_, _, _| changed_a_file());
    run_to_the_join(&mut run);
    assert_eq!(run.kept, [["lint", "test"]]);
    assert_eq!(
        run.reads("ship", "checks.lanes.lint.changes"),
        "1 file changed (+1 \u{2212}0): a.ts"
    );
    assert_eq!(
        run.reads("ship", "checks.lanes.lint.diff"),
        "diff --git a/a.ts b/a.ts\n"
    );
    assert_eq!(run.reads("ship", "checks.lanes.test.diff"), "");
    assert_eq!(
        run.reads("ship", "checks.lanes"),
        "lint: ok, 1 file changed (+1 \u{2212}0): a.ts\n  lint clean\ntest: ok, no files changed\n  3 passed"
    );
}

/// Lanes whose changes conflict hold the run at the block's join, which gives `status`
/// `merge_conflict`; once nothing conflicts any more, the run goes on after the block, which gives
/// `ok`.
#[test]
fn a_conflict_holds_the_run_at_the_join_until_its_resolved() {
    let graph = compile(&checks(""), &[]);
    let conflict = MergeConflict {
        block: "Checks".to_owned(),
        dir: "/runs/1/worktree".into(),
        files: vec![factory_workflows::ConflictFile {
            path: "a.ts".to_owned(),
            lanes: vec!["lint".to_owned(), "test".to_owned()],
        }],
        lanes: Vec::new(),
    };
    let mut run = Lanes::new(&graph);
    let merged = conflict.clone();
    run.merge = Box::new(move |_, _, _| LaneMerge {
        conflict: Some(merged.clone()),
        ..changed_a_file()
    });
    run_to_the_join(&mut run);
    assert!(run.waiting.is_empty() && run.ended.is_empty());
    assert_eq!(run.end, None);
    let [held] = run.held.as_slice() else {
        panic!("held at one join: {:?}", run.held);
    };
    assert_eq!(held.conflict.as_ref(), Some(&conflict));
    assert_eq!(held.lane_end, None);
    let status = |position: &RunPosition| position.scope().step_outputs["checks.status"].clone();
    assert_eq!(status(held), "merge_conflict");

    let past = past_conflict(&graph, held.clone());
    let [start] = past.start.as_slice() else {
        panic!("it goes on after the block: {:?}", past.start);
    };
    assert_eq!(start.position.node.to_string(), "ship");
    assert_eq!(start.position.conflict, None);
    assert_eq!(status(&start.position), "ok");
    assert_eq!(
        start.position.scope().step_outputs["checks.lanes.lint.changes"],
        "1 file changed (+1 \u{2212}0): a.ts"
    );
}

/// The conflict [`checks`]' lanes run into: both changed `a.ts`.
fn a_ts_conflict() -> MergeConflict {
    MergeConflict {
        block: "Checks".to_owned(),
        dir: "/runs/1/worktree".into(),
        files: vec![factory_workflows::ConflictFile {
            path: "a.ts".to_owned(),
            lanes: vec!["lint".to_owned(), "test".to_owned()],
        }],
        lanes: Vec::new(),
    }
}

/// [`checks`] with `on_merge_conflict:` steps (BRUK-177), `resolve` then `tidy`, and `more`, the
/// block's settings besides them.
fn checks_resolving(more: &str) -> String {
    checks(&format!(
        "    on_merge_conflict:
      - {{ kind: shell_command, id: resolve, name: Resolve, command: resolve }}
      - {{ kind: shell_command, id: tidy, name: Tidy, command: tidy }}
{more}"
    ))
}

/// Lanes whose changes conflict take a block with `on_merge_conflict:` steps to them (BRUK-177),
/// rather than holding the run: they read the conflict in `conflicts` and `conflicts.files`, and
/// the block's `status` `merge_conflict`. Once they're done, the run comes back to the join with
/// the conflict, for the runner to check; once none is left, it goes on after the block, which
/// gives `ok`.
#[test]
fn a_conflict_runs_the_blocks_on_merge_conflict_steps_then_comes_back_to_its_join() {
    let graph = compile(&checks_resolving(""), &[]);
    let mut run = Lanes::new(&graph);
    run.merge = Box::new(|_, _, _| LaneMerge {
        conflict: Some(a_ts_conflict()),
        ..changed_a_file()
    });
    run_to_the_join(&mut run);
    assert!(run.held.is_empty() && run.checked.is_empty());
    assert_eq!(run.end, None);
    assert_eq!(run.waiting(), ["checks/resolve"]);
    assert_eq!(
        run.reads("checks/resolve", "checks.status"),
        "merge_conflict"
    );
    assert_eq!(
        run.reads("checks/resolve", "checks.conflicts"),
        "a.ts (lint, test)"
    );
    assert_eq!(
        run.reads("checks/resolve", "checks.conflicts.files"),
        "a.ts"
    );
    assert!(
        run.notices.contains(
            &"The lanes of parallel block 'Checks' changed a.ts (lint, test) in ways that conflict, so its on_merge_conflict steps run."
                .to_owned()
        ),
        "{:?}",
        run.notices
    );
    let position = &run.waiting[0].position;
    assert_eq!(position.resolving, [a_ts_conflict()]);
    assert_eq!(position.conflict, None);

    run.start_all();
    run.done("checks/resolve", "resolved");
    assert_eq!(run.waiting(), ["checks/tidy"]);
    run.start_all();
    run.done("checks/tidy", "tidied");
    assert!(run.waiting.is_empty() && run.held.is_empty());
    assert_eq!(run.end, None);
    let [checked] = run.checked.as_slice() else {
        panic!("back at one join: {:?}", run.checked);
    };
    assert_eq!(checked.node.to_string(), "checks");
    assert_eq!(checked.conflict, Some(a_ts_conflict()));
    assert!(checked.resolving.is_empty());

    let past = past_conflict(&graph, checked.clone());
    let [start] = past.start.as_slice() else {
        panic!("it goes on after the block: {:?}", past.start);
    };
    assert_eq!(start.position.node.to_string(), "ship");
    let outputs = &start.position.scope().step_outputs;
    assert_eq!(outputs["checks.status"], "ok");
    assert_eq!(outputs["checks.conflicts"], "a.ts (lint, test)");
    assert_eq!(outputs["tidy.stdout"], "tidied");
}

/// A block whose lanes' changes don't conflict never runs its `on_merge_conflict:` steps, and gives
/// empty `conflicts` and `conflicts.files`.
#[test]
fn without_a_conflict_the_on_merge_conflict_steps_dont_run() {
    let graph = compile(&checks_resolving(""), &[]);
    let mut run = Lanes::new(&graph);
    run.merge = Box::new(|_, _, _| changed_a_file());
    run_to_the_join(&mut run);
    assert_eq!(run.waiting(), ["ship"]);
    assert_eq!(run.reads("ship", "checks.status"), "ok");
    assert_eq!(run.reads("ship", "checks.conflicts"), "");
    assert!(
        run.waiting[0]
            .position
            .scope()
            .step_outputs
            .contains_key("checks.conflicts.files")
    );
}

/// An `on_merge_conflict:` step that fails fails the block (BRUK-177): its `on_failure:` takes it,
/// reading `status` `failed`, or the run fails, saying both what conflicted and what failed.
#[test]
fn a_failing_on_merge_conflict_step_fails_the_block() {
    let graph = compile(
        &checks_resolving(
            "    on_failure:
      steps:
        - { kind: shell_command, id: report, name: Report, command: report }
      then: continue
",
        ),
        &[],
    );
    let mut run = Lanes::new(&graph);
    run.merge = Box::new(|_, _, _| LaneMerge {
        conflict: Some(a_ts_conflict()),
        ..changed_a_file()
    });
    run_to_the_join(&mut run);
    run.start_all();
    run.fail("checks/resolve", "can't tell which to keep");
    assert!(run.checked.is_empty() && run.held.is_empty());
    assert_eq!(run.waiting(), ["report"]);
    assert_eq!(run.reads("report", "checks.status"), "failed");
    let position = &run.waiting[0].position;
    assert!(position.resolving.is_empty());
    assert_eq!(
        position.failures,
        [HandledFailure {
            step: "Checks".to_owned(),
            error: "parallel block 'Checks' had a merge conflict, and its on_merge_conflict step 'Resolve' failed: can't tell which to keep".to_owned(),
            retry: None,
        }]
    );
    run.start_all();
    run.done("report", "reported");
    assert_eq!(run.waiting(), ["ship"]);

    let graph = compile(&checks_resolving(""), &[]);
    let mut run = Lanes::new(&graph);
    run.merge = Box::new(|_, _, _| LaneMerge {
        conflict: Some(a_ts_conflict()),
        ..changed_a_file()
    });
    run_to_the_join(&mut run);
    run.start_all();
    run.fail("checks/resolve", "can't tell which to keep");
    assert!(run.waiting.is_empty());
    assert_eq!(
        run.end,
        Some(Err(
            "parallel block 'Checks' had a merge conflict, and its on_merge_conflict step 'Resolve' failed: can't tell which to keep"
                .to_owned()
        ))
    );
}

/// A run held at an `on_merge_conflict:` step goes on from there with the conflict it resolves; a
/// position there without one was saved for another workflow.
#[test]
fn a_run_held_in_on_merge_conflict_steps_goes_on_with_its_conflict() {
    let graph = compile(&checks_resolving(""), &[]);
    let mut run = Lanes::new(&graph);
    run.merge = Box::new(|_, _, _| LaneMerge {
        conflict: Some(a_ts_conflict()),
        ..changed_a_file()
    });
    run_to_the_join(&mut run);
    let held = run.waiting[0].position.clone();
    let resumed = resume(&graph, vec![held.clone()]).expect("it goes on");
    let (path, position) = at(&resumed);
    assert_eq!(path, "checks/resolve");
    assert_eq!(position.resolving, [a_ts_conflict()]);

    let lost = RunPosition {
        resolving: Vec::new(),
        ..held
    };
    assert!(resume(&graph, vec![lost]).is_err());
}

/// [`checks`] under `join: pick` (BRUK-178), its `pick:` steps `pick` (as the workflow file has
/// them), and `more`, the block's settings besides them.
fn checks_picking(pick: &str, more: &str) -> String {
    checks(&format!("    join: pick\n    pick:\n{pick}{more}"))
}

/// A `pick:` step: an agent that judges the lanes and names one.
const JUDGE: &str = "      - { kind: agent_task, id: judge, name: Judge, prompt: 'Pick one of {{ steps.checks.lanes }}' }\n";

/// A `join: pick` block (BRUK-178) keeps no lane's changes as its lanes join: every lane runs to
/// its end, and its `pick:` steps run, reading what the block gives, with the lanes that succeeded
/// in the run's position. Once a judging agent names one (its reply trimmed), the run comes back to
/// the join with it, for the runner to bring in, and the block gives it as `picked`; then the run
/// goes on after the block.
#[test]
fn a_pick_blocks_pick_steps_choose_the_lane_it_keeps() {
    let graph = compile(&checks_picking(JUDGE, ""), &[]);
    let mut run = Lanes::new(&graph);
    run.merge = Box::new(|_, _, _| changed_a_file());
    run_to_the_join(&mut run);
    assert_eq!(run.kept, [Vec::<String>::new()]);
    assert!(run.stop.is_empty() && run.held.is_empty());
    assert_eq!(run.waiting(), ["checks/judge"]);
    assert_eq!(run.reads("checks/judge", "checks.status"), "ok");
    assert_eq!(run.reads("checks/judge", "checks.picked"), "");
    assert_eq!(
        run.reads("checks/judge", "checks.lanes.lint.diff"),
        "diff --git a/a.ts b/a.ts\n"
    );
    assert!(
        run.notices.contains(
            &"Parallel block 'Checks' is done with its lanes, so its pick steps choose the one it keeps: 'lint' or 'test'."
                .to_owned()
        ),
        "{:?}",
        run.notices
    );
    let position = &run.waiting[0].position;
    assert_eq!(
        position.picking,
        [LanePick {
            block: "checks".parse().unwrap(),
            lanes: vec!["lint".to_owned(), "test".to_owned()],
            copies: Vec::new(),
        }]
    );
    assert!(position.copies.is_empty());

    run.start_all();
    run.done("checks/judge", "  test\n");
    assert!(run.waiting.is_empty() && run.held.is_empty());
    assert_eq!(run.end, None);
    let [picked] = run.picked.as_slice() else {
        panic!("back at one join: {:?}", run.picked);
    };
    assert_eq!(picked.lane, "test");
    assert_eq!(picked.pick.lanes, ["lint", "test"]);
    assert_eq!(picked.position.node.to_string(), "checks");
    assert!(picked.position.picking.is_empty());
    assert_eq!(
        picked.position.scope().step_outputs["checks.picked"],
        "test"
    );
    assert!(
        run.notices
            .contains(&"Parallel block 'Checks' keeps lane 'test'.".to_owned()),
        "{:?}",
        run.notices
    );

    let past = past_pick(&graph, picked.position.clone(), None);
    let [start] = past.start.as_slice() else {
        panic!("it goes on after the block: {:?}", past.start);
    };
    assert_eq!(start.position.node.to_string(), "ship");
    let outputs = &start.position.scope().step_outputs;
    assert_eq!(outputs["checks.status"], "ok");
    assert_eq!(outputs["checks.picked"], "test");
    assert_eq!(outputs["judge.output"], "  test\n");
}

/// A gate written `choices: lanes` picks by the choice a person makes, its `choice` (BRUK-178).
#[test]
fn a_gate_offering_the_lanes_picks_by_its_choice() {
    let graph = compile(
        &checks_picking(
            "      - { kind: approval_gate, id: choose, name: Choose, choices: lanes }\n",
            "",
        ),
        &[],
    );
    let mut run = Lanes::new(&graph);
    run_to_the_join(&mut run);
    assert_eq!(run.waiting(), ["checks/choose"]);
    run.start_all();
    let mut outputs = step_outputs("choose", 0, "", "", "");
    outputs.insert("choose.choice".to_owned(), "lint".to_owned());
    run.end_step(
        "checks/choose",
        StepEnd::Done {
            capture: StepOutputCapture::default(),
            outputs,
        },
    );
    let [picked] = run.picked.as_slice() else {
        panic!("back at one join: {:?}", run.picked);
    };
    assert_eq!(picked.lane, "lint");
}

/// The `pick:` steps choose only between the lanes that succeeded (BRUK-178): a lane that fails
/// doesn't stop the others, and isn't offered. Naming no lane that succeeded fails the block, as
/// does a `pick:` step that fails; once every lane fails, the block fails without them running.
#[test]
fn a_pick_that_names_no_lane_that_succeeded_fails_the_block() {
    let graph = compile(&checks_picking(JUDGE, ""), &[]);
    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.fail("checks/lint/lint", "2 problems");
    assert!(run.stop.is_empty());
    run.done("checks/test/unit", "12 passed");
    run.start_all();
    run.done("checks/test/e2e", "3 passed");
    assert_eq!(run.waiting(), ["checks/judge"]);
    assert_eq!(
        run.reads("checks/judge", "checks.lanes.lint.status"),
        "failed"
    );
    assert_eq!(run.waiting[0].position.picking[0].lanes, ["test"]);
    run.start_all();
    run.done("checks/judge", "lint");
    assert!(run.picked.is_empty() && run.waiting.is_empty());
    assert_eq!(
        run.end,
        Some(Err(
            "parallel block 'Checks' couldn't pick a lane: its pick steps named 'lint', which isn't 'test'"
                .to_owned()
        ))
    );

    // Its `on_failure:` takes it, reading `status` `failed`.
    let graph = compile(
        &checks_picking(
            JUDGE,
            "    on_failure:
      steps:
        - { kind: shell_command, id: report, name: Report, command: report }
      then: continue
",
        ),
        &[],
    );
    let mut run = Lanes::new(&graph);
    run_to_the_join(&mut run);
    run.start_all();
    run.done(
        "checks/judge",
        "Both are good, but the first one is cleaner.\nlint",
    );
    assert_eq!(run.waiting(), ["report"]);
    assert_eq!(run.reads("report", "checks.status"), "failed");
    assert_eq!(
        run.waiting[0].position.failures,
        [HandledFailure {
            step: "Checks".to_owned(),
            error: "parallel block 'Checks' couldn't pick a lane: its pick steps named 'Both are good, but the first one is cleaner.…', which isn't 'lint' or 'test'".to_owned(),
            retry: None,
        }]
    );

    let mut run = Lanes::new(&graph);
    run_to_the_join(&mut run);
    run.start_all();
    run.fail("checks/judge", "the agent gave up");
    assert_eq!(run.waiting(), ["report"]);
    assert_eq!(run.reads("report", "checks.status"), "failed");
    let position = &run.waiting[0].position;
    assert!(position.picking.is_empty());
    assert_eq!(
        position.failures[0].error,
        "parallel block 'Checks' couldn't pick a lane: its pick step 'Judge' failed: the agent gave up"
    );

    let graph = compile(&checks_picking(JUDGE, ""), &[]);
    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.fail("checks/lint/lint", "2 problems");
    run.fail("checks/test/unit", "1 failed");
    assert!(run.waiting.is_empty());
    assert_eq!(
        run.end,
        Some(Err(
            "every lane of parallel block 'Checks' failed: 'lint': 2 problems; 'test': 1 failed"
                .to_owned()
        ))
    );
}

/// A run held in a block's `pick:` steps goes on from there with the lanes they choose between; a
/// position there without them was saved for another workflow. Once the runner couldn't bring the
/// picked lane's changes in, the block fails, saying why.
#[test]
fn a_run_held_in_pick_steps_goes_on_with_its_lanes() {
    let graph = compile(&checks_picking(JUDGE, ""), &[]);
    let mut run = Lanes::new(&graph);
    run_to_the_join(&mut run);
    let held = run.waiting[0].position.clone();
    let resumed = resume(&graph, vec![held.clone()]).expect("it goes on");
    let (path, position) = at(&resumed);
    assert_eq!(path, "checks/judge");
    assert_eq!(position.picking.len(), 1);
    let lost = RunPosition {
        picking: Vec::new(),
        ..held
    };
    assert!(resume(&graph, vec![lost]).is_err());

    run.start_all();
    run.done("checks/judge", "lint");
    let picked = run.picked.pop().expect("back at the join");
    let failed = past_pick(
        &graph,
        picked.position,
        Some("no space left on device".to_owned()),
    );
    assert_eq!(
        ending(&failed),
        Err(
            "parallel block 'Checks' couldn't bring in the changes of the lane it picked: no space left on device"
                .to_owned()
        )
    );
}

/// A block whose lanes' changes couldn't be brought in fails, saying why.
#[test]
fn a_block_whose_lanes_changes_cant_come_in_fails() {
    let graph = compile(&checks(""), &[]);
    let mut run = Lanes::new(&graph);
    run.merge = Box::new(|_, _, _| LaneMerge {
        error: Some("no space left on device".to_owned()),
        ..changed_a_file()
    });
    run_to_the_join(&mut run);
    assert!(run.waiting.is_empty());
    assert_eq!(
        run.end,
        Some(Err(
            "parallel block 'Checks' couldn't bring its lanes' changes in: no space left on device"
                .to_owned()
        ))
    );
}

/// A lane with no steps is done at once; blocks nest in lanes, and a block in a loop is a step of
/// its attempts, whose exit conditions read how its lanes ended.
#[test]
fn blocks_nest_and_a_block_in_a_loop_is_one_of_its_attempts_steps() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: tries
    name: Tries
    max_attempts: 3
    exit_conditions:
      - { step: outer, field: lanes.inner.status, operator: equals, expected: ok }
    steps:
      - kind: parallel
        id: outer
        name: Outer
        lanes:
          - id: idle
            steps: []
          - id: inner
            steps:
              - kind: parallel
                id: deep
                name: Deep
                lanes:
                  - id: a
                    steps:
                      - { kind: shell_command, id: a, name: A, command: a, writes: false }
                  - id: b
                    steps:
                      - { kind: shell_command, id: b, name: B, command: b, writes: false }
              - { kind: shell_command, id: after, name: After, command: after, writes: false }
",
        &[],
    );
    let mut run = Lanes::new(&graph);
    assert_eq!(run.ended(), ["tries/outer:idle=ok"]);
    assert_eq!(
        run.start_all(),
        ["tries/outer/inner/deep/a/a", "tries/outer/inner/deep/b/b"]
    );
    run.done("tries/outer/inner/deep/a/a", "a");
    run.fail("tries/outer/inner/deep/b/b", "b broke");
    // The deep block failed, so the inner lane did, and the outer block, and the attempt with it.
    assert_eq!(run.end, None);
    assert_eq!(
        run.start_all(),
        ["tries/outer/inner/deep/a/a", "tries/outer/inner/deep/b/b"]
    );
    run.done("tries/outer/inner/deep/a/a", "a");
    run.done("tries/outer/inner/deep/b/b", "b");
    assert_eq!(run.start_all(), ["tries/outer/inner/after"]);
    run.done("tries/outer/inner/after", "after");
    assert_eq!(run.end, Some(Ok(())));
}

/// A held run's lanes that had ended wait at their block's join again when it goes on.
#[test]
fn a_held_run_goes_on_with_the_lanes_that_had_ended() {
    let graph = compile(&checks(""), &[]);
    let mut run = Lanes::new(&graph);
    run.start_all();
    run.done("build", "built");
    run.start_all();
    run.done("checks/lint/lint", "lint clean");
    let mut saved: Vec<RunPosition> = run.ended.clone();
    saved.extend(run.running.iter().map(|start| start.position.clone()));

    let resumed = resume(&graph, saved).unwrap();
    assert_eq!(resumed.ended.len(), 1);
    assert_eq!(resumed.start.len(), 1);
    let mut run = Lanes::new(&graph);
    run.waiting.clear();
    run.running.clear();
    run.take(resumed);
    assert_eq!(run.ended(), ["checks:lint=ok"]);
    assert_eq!(run.start_all(), ["checks/test/unit"]);
    run.done("checks/test/unit", "12 passed");
    run.start_all();
    run.done("checks/test/e2e", "3 passed");
    assert_eq!(run.waiting(), ["ship"]);
    assert_eq!(run.reads("ship", "lint.output"), "lint clean");

    // A lane its workflow no longer has can't go on.
    let mut gone = run.waiting[0].position.clone();
    gone.node = "checks".parse().unwrap();
    gone.lane_end = Some(LaneEnd {
        lane: "docs".to_owned(),
        status: LaneStatus::Ok,
        error: String::new(),
    });
    assert!(resume(&graph, vec![gone]).is_err());
}

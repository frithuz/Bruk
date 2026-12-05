//! The scheduler on its own (BRUK-169): where a run goes from each step, and what it carries
//! there, without running any step.

use factory_workflows::definitions::{BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BrukCatalog};

use super::*;
use crate::steps::step_outputs;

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

/// How `schedule` ends the run: `Ok(())`, or its error and the notices its fallback steps leave.
fn ending(schedule: &Schedule) -> Result<(), (String, Vec<String>)> {
    assert!(
        schedule.start.is_empty(),
        "it goes on: {:?}",
        schedule.start
    );
    match schedule.end.as_ref().expect("the run ended") {
        Ending::Succeeded => Ok(()),
        Ending::Failed { error, fallbacks } => Err((
            error.to_string(),
            fallbacks.iter().map(|ran| ran.notice.clone()).collect(),
        )),
    }
}

#[test]
fn a_run_goes_from_step_to_step_keeping_what_each_gave_to_its_end() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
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
    let graph = compile("id: wf\nname: Wf\nnodes: []\n", &[]);
    assert_eq!(ending(&start(&graph, inputs(&[]))), Ok(()));
}

#[test]
fn a_step_that_fails_fails_the_run_with_its_error() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
  - { kind: shell_command, id: build, name: Build, command: make }
  - { kind: shell_command, id: ship, name: Ship, command: make ship }
",
        &[],
    );
    let run = failed(&graph, start(&graph, inputs(&[])), "it broke");
    assert_eq!(
        ending(&run),
        Err(("process execution failed: it broke".to_owned(), Vec::new()))
    );
}

/// A loop starts at its first attempt with nothing to wait for; each attempt that doesn't pass
/// begins another, with what the one before gave as `loop.previous`, until one passes and the run
/// goes on after the loop.
#[test]
fn a_loop_starts_another_attempt_until_one_passes_then_goes_on() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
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
nodes:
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

/// A loop out of attempts runs its fallback step, and then the run fails with the loop's reason,
/// saying so in the last step's transcript; a fallback step that fails is reported beside it.
#[test]
fn a_loop_out_of_attempts_runs_its_fallback_step_and_the_run_fails_with_its_reason() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 2
    on_exhausted: go_to_fallback_step
    fallback: { kind: comment_on_issue, id: report, name: Report failure, body: Gave up }
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
  - { kind: shell_command, id: after, name: After, command: echo after }
",
        &[],
    );
    let to_fallback = || {
        let run = done(&graph, start(&graph, inputs(&[])), 1, "failed");
        let run = done(&graph, run, 1, "failed again");
        assert_eq!(step(&run), "fix/report");
        // Out of attempts, the loop no longer has one.
        assert_eq!(at(&run).1.scope().loop_attempt, None);
        assert_eq!(at(&run).1.loops.len(), 1, "the fallback step is the loop's");
        run
    };

    let run = done(&graph, to_fallback(), 0, "commented");
    assert_eq!(
        ending(&run),
        Err((
            "process execution failed: loop 'Fix' exhausted 2 attempts".to_owned(),
            vec![
                "'Fix' ran out of its 2 attempts, so its fallback step 'Report failure' ran. The \
                 run stops here, failed."
                    .to_owned()
            ]
        ))
    );
    let Some(Ending::Failed { fallbacks, .. }) = &run.end else {
        panic!("it failed");
    };
    assert_eq!(
        (fallbacks[0].loop_id.as_str(), fallbacks[0].step_id.as_str()),
        ("fix", "report")
    );
    assert_eq!(fallbacks[0].failure, None);

    let run = failed(&graph, to_fallback(), "the tracker is down");
    assert_eq!(
        ending(&run),
        Err((
            "process execution failed: loop 'Fix' exhausted 2 attempts; its fallback step 'Report \
             failure' failed: the tracker is down"
                .to_owned(),
            vec![
                "'Fix' ran out of its 2 attempts, so its fallback step 'Report failure' ran, and it \
                 failed: the tracker is down. The run stops here, failed."
                    .to_owned()
            ]
        ))
    );
}

/// Out of attempts, a loop with no fallback step fails the run, asks its gate whether to go on,
/// or goes on, as it says.
#[test]
fn a_loop_out_of_attempts_fails_asks_or_goes_on_as_it_says() {
    let workflow = |on_exhausted: &str| {
        compile(
            &format!(
                "id: wf
name: Wf
nodes:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 1
    on_exhausted: {on_exhausted}
    steps:
      - {{ kind: shell_command, id: test, name: Test, command: make test }}
  - {{ kind: shell_command, id: after, name: After, command: echo after }}
"
            ),
            &[],
        )
    };
    let graph = workflow("fail_run");
    let run = done(&graph, start(&graph, inputs(&[])), 1, "failed");
    assert_eq!(
        ending(&run),
        Err((
            "process execution failed: loop 'Fix' exhausted 1 attempts".to_owned(),
            Vec::new()
        ))
    );

    let graph = workflow("ask_approval");
    let run = done(&graph, start(&graph, inputs(&[])), 1, "failed");
    assert_eq!(step(&run), "fix/fix_exhausted");
    let run = done(&graph, run, 0, "Approved");
    assert_eq!(step(&run), "after");
    assert_eq!(at(&run).1.loops, []);

    let graph = workflow("continue_next");
    let run = done(&graph, start(&graph, inputs(&[])), 1, "failed");
    assert_eq!(step(&run), "after");
}

/// A composite's steps render in a scope of their own, with its inputs as its step gives them,
/// its defaults and what the steps before it gave; coming out, it gives the scope around it its
/// outputs. Directly in a loop, it is one of the attempt's steps, under its id.
#[test]
fn a_composites_steps_render_in_a_scope_of_their_own_and_give_back_its_outputs() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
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
nodes:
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
nodes:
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

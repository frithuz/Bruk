//! Bind the shared behavior cases to the existing scheduler. The adapter supplies outcomes and
//! reports what the scheduler actually asked for, including work that starts concurrently.

use super::behavior::{Case, Observation, Reply};
use super::*;

fn graph(case: Case) -> WorkflowGraph {
    match case {
        Case::FixIssue => {
            let catalog = BrukCatalog::builtin_only();
            WorkflowGraph::compile(catalog.resolve_workflow("fix-issue").unwrap(), &catalog)
        }
        Case::Branch => branching(),
        Case::Handler => failing_handler(),
        Case::All => compile(&checks(""), &[]),
        Case::First => compile(&checks("    join: first"), &[]),
        Case::Wait => compile(
            "id: wf
name: Wf
steps:
  - kind: loop
    id: retry
    name: Retry
    max_attempts: 2
    wait_between: five_seconds
    steps:
      - { kind: shell_command, id: check, name: Check, command: check }
",
            &[],
        ),
    }
}

fn reply(id: &str, result: Reply) -> StepEnd {
    let (exit_code, output) = match result {
        Reply::Error(reason) => return StepEnd::Failed(RunnerError::Process(reason.into())),
        Reply::Exit(code, output) => (code, output),
        Reply::Answer(choice, note) => (i32::from(choice != "approve"), note),
    };
    let mut outputs = step_outputs(id, exit_code, output, "", output);
    if let Reply::Answer(choice, _) = result {
        outputs.insert(format!("{id}.choice"), choice.into());
    }
    StepEnd::Done {
        capture: StepOutputCapture {
            exit_code,
            stdout: output.into(),
            stderr: String::new(),
            output: output.into(),
        },
        outputs,
    }
}

fn ids(paths: &[String]) -> Vec<&str> {
    paths
        .iter()
        .map(|path| path.rsplit('/').next().unwrap())
        .collect()
}

pub(super) fn drive(case: Case, trace: &[Observation]) {
    use Observation::*;
    let graph = graph(case);
    let initial = inputs(&[
        ("issue", "#7 App crashes on start"),
        ("test_command", "make test"),
        ("run.title", "Issue #7: App crashes on start"),
    ]);
    let mut run = Lanes::from_schedule(&graph, start(&graph, initial));
    let mut clock = 0;
    for event in trace {
        match *event {
            Start(expected) => {
                let work = if clock >= run.ready_at {
                    run.start_all()
                } else {
                    Vec::new()
                };
                assert_eq!(ids(&work), expected);
            }
            Finish(id, result) => {
                let work = run
                    .running
                    .iter()
                    .find(|work| work.position.node.id() == Some(id))
                    .unwrap_or_else(|| panic!("{id} was not requested"));
                if !matches!(result, Reply::Error(_)) {
                    let gate = matches!(
                        graph.node(work.node).step(),
                        Some(WorkflowNodeDef::ApprovalGate(_))
                    );
                    assert_eq!(
                        matches!(result, Reply::Answer(..)),
                        gate,
                        "gate reply mismatch for {id}"
                    );
                }
                run.ready_at = clock;
                run.end_step(&work.position.node.to_string(), reply(id, result));
            }
            HoldAndResume => {
                assert!(run.waiting.is_empty());
                let mut saved = std::mem::take(&mut run.ended);
                saved.extend(run.running.drain(..).map(|work| work.position));
                let checkpoint = serde_json::to_string(&saved).unwrap();
                run.take(resume(&graph, serde_json::from_str(&checkpoint).unwrap()).unwrap());
            }
            Skipped(expected) => assert_eq!(ids(&std::mem::take(&mut run.skipped)), expected),
            Stop(expected) => assert_eq!(ids(&std::mem::take(&mut run.stop)), expected),
            Kept(expected) => assert_eq!(std::mem::take(&mut run.kept), [expected]),
            AdvanceSeconds(delta) => clock += delta,
            TextContains(expected) => {
                let [work] = run.running.as_slice() else {
                    panic!("expected one invocation")
                };
                let text = match graph.node(work.node).step().unwrap() {
                    WorkflowNodeDef::AgentTask(step) => &step.prompt,
                    WorkflowNodeDef::CommentOnIssue(step) => &step.body,
                    other => panic!("unexpected work: {other:?}"),
                };
                let rendered = work.position.scope().render(text);
                assert!(
                    rendered.contains(expected),
                    "{rendered:?} must contain {expected:?}"
                );
            }
            Output(key, value) => {
                let [work] = run.running.as_slice() else {
                    panic!("expected one invocation")
                };
                assert_eq!(work.position.scope().step_outputs[key], value);
            }
            Succeeded => assert_eq!(run.end.take(), Some(Ok(()))),
            Failed(parts) => {
                let error = run.end.take().unwrap().unwrap_err();
                let mut rest = error.as_str();
                for part in parts {
                    rest = rest
                        .split_once(part)
                        .unwrap_or_else(|| panic!("{error:?} should include {parts:?} in order"))
                        .1;
                }
            }
        }
    }
    assert!(run.end.is_none() && run.waiting.is_empty() && run.running.is_empty());
    assert!(run.skipped.is_empty() && run.stop.is_empty() && run.kept.is_empty());
}

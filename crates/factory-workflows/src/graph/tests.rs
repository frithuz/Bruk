use std::collections::BTreeMap;

use super::*;
use crate::definitions::{
    BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BRUK_WORKFLOWS_SUBDIR, BrukCatalog,
    DiagnosticSeverity, WorkflowDef,
};

/// A project with the workflow `yaml` (its id `wf`) and the composites `composites` (by file
/// name), loaded with Bruk's built-in definitions.
fn catalog_with(yaml: &str, composites: &[(&str, &str)]) -> (BrukCatalog, WorkflowDef) {
    let dir = tempfile::TempDir::new().unwrap();
    let bruk = dir.path().join(BRUK_CONFIG_DIR);
    let workflows = bruk.join(BRUK_WORKFLOWS_SUBDIR);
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
    (catalog, workflow)
}

fn compile(yaml: &str, composites: &[(&str, &str)]) -> WorkflowGraph {
    let (catalog, workflow) = catalog_with(yaml, composites);
    WorkflowGraph::compile(&workflow, &catalog)
}

fn paths(graph: &WorkflowGraph, nodes: impl IntoIterator<Item = NodeId>) -> Vec<String> {
    nodes
        .into_iter()
        .map(|id| graph.node(id).path.to_string())
        .collect()
}

fn planned(graph: &WorkflowGraph) -> Vec<String> {
    graph
        .planned_steps()
        .iter()
        .map(|node| node.path.to_string())
        .collect()
}

/// Every edge, as `from -kind-> to`, by path, `end:ok` and `end:failed` for the run's ends.
fn edges(graph: &WorkflowGraph) -> Vec<String> {
    graph
        .edges()
        .iter()
        .map(|edge| {
            let to = match edge.to {
                EdgeTarget::Node(to) => graph.node(to).path.to_string(),
                EdgeTarget::End(RunEnd::Succeeded) => "end:ok".to_owned(),
                EdgeTarget::End(RunEnd::Failed) => "end:failed".to_owned(),
            };
            format!("{} -{:?}-> {to}", graph.node(edge.from).path, edge.kind)
        })
        .collect()
}

fn messages(graph: &WorkflowGraph) -> Vec<String> {
    graph.problems().iter().map(ToString::to_string).collect()
}

#[test]
fn every_built_in_workflow_and_composite_compiles_without_problems() {
    let catalog = BrukCatalog::builtin_only();
    let workflows = catalog.effective_workflows();
    assert!(!workflows.is_empty());
    for workflow in workflows {
        let graph = WorkflowGraph::compile(workflow, &catalog);
        assert_eq!(graph.problems(), [], "{}", workflow.id);
        assert!(graph.entry().is_some(), "{}", workflow.id);
    }
    let composites = catalog.effective_composites();
    assert!(!composites.is_empty());
    for composite in composites {
        let graph = WorkflowGraph::compile_composite(composite, &catalog);
        assert_eq!(graph.problems(), [], "{}", composite.id);
    }
}

/// The fix-issue workflow, through its two composites: its steps under the composite steps that
/// run them, the loop's check, and the edges a run takes between them.
#[test]
fn the_fix_issue_workflow_compiles_into_its_steps_loop_and_composites() {
    let catalog = BrukCatalog::builtin_only();
    let workflow = catalog.resolve_workflow("fix-issue").unwrap();
    let graph = WorkflowGraph::compile(workflow, &catalog);

    assert_eq!(
        paths(&graph, (0..graph.nodes().len()).map(NodeId)),
        [
            "read_plan",
            "fix_loop/fix_loop/implement",
            "fix_loop/fix_loop/run_tests",
            "fix_loop/fix_loop",
            "fix_loop/fix_loop/report_failure",
            "review_pr/review_gate",
            "review_pr/open_pr",
        ]
    );
    assert_eq!(
        edges(&graph),
        [
            "read_plan -Next-> fix_loop/fix_loop/implement",
            "fix_loop/fix_loop/implement -Next-> fix_loop/fix_loop/run_tests",
            "fix_loop/fix_loop/run_tests -Next-> fix_loop/fix_loop",
            "fix_loop/fix_loop -LoopBack-> fix_loop/fix_loop/implement",
            "fix_loop/fix_loop -Failure-> fix_loop/fix_loop/report_failure",
            "fix_loop/fix_loop -LoopExit-> review_pr/review_gate",
            "fix_loop/fix_loop/report_failure -Next-> end:failed",
            "review_pr/review_gate -Approve-> review_pr/open_pr",
            "review_pr/open_pr -Next-> end:ok",
        ]
    );
    assert_eq!(graph.entry(), graph.node_at(&"read_plan".parse().unwrap()));

    // The composites are regions with template scopes of their own; the loop is a region in one.
    let kinds: Vec<(String, Option<String>, &str)> = graph
        .regions()
        .iter()
        .map(|region| {
            (
                region.path.to_string(),
                region
                    .parent
                    .map(|parent| graph.region(parent).path.to_string()),
                match &region.kind {
                    RegionKind::Loop { .. } => "loop",
                    RegionKind::Composite { .. } => "composite",
                },
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("fix_loop".to_owned(), None, "composite"),
            (
                "fix_loop/fix_loop".to_owned(),
                Some("fix_loop".to_owned()),
                "loop"
            ),
            ("review_pr".to_owned(), None, "composite"),
        ]
    );
    let run_tests = graph
        .node_at(&"fix_loop/fix_loop/run_tests".parse().unwrap())
        .unwrap();
    let node = graph.node(run_tests);
    assert_eq!(node.region, Some(RegionId(1)));
    assert_eq!(node.scope, Some(RegionId(0)));
    assert!(graph.is_in(run_tests, RegionId(0)));
    assert!(!graph.is_in(run_tests, RegionId(2)));
    assert_eq!(graph.node(NodeId(0)).scope, None);
    let RegionKind::Loop { def, check } = &graph.region(RegionId(1)).kind else {
        panic!("a loop");
    };
    assert_eq!(graph.node(*check).kind, NodeKind::LoopCheck(RegionId(1)));
    assert_eq!(def.max_attempts, 5);
    assert!(def.steps.is_empty() && def.fallback.is_none());

    // Walking it straight through visits the steps the run view plans, the loop's once, and not
    // its fallback step.
    assert_eq!(
        planned(&graph),
        [
            "read_plan",
            "fix_loop/fix_loop/implement",
            "fix_loop/fix_loop/run_tests",
            "review_pr/review_gate",
            "review_pr/open_pr",
        ]
    );
    assert_eq!(
        paths(&graph, graph.walk()),
        [
            "read_plan",
            "fix_loop/fix_loop/implement",
            "fix_loop/fix_loop/run_tests",
            "fix_loop/fix_loop",
            "review_pr/review_gate",
            "review_pr/open_pr",
        ]
    );
}

/// Walking the graph plans the steps as the runner listed them before it had one: a loop's steps
/// under its id, a composite's under the composite step's (twice, for one used twice), and a
/// composite the catalog doesn't have, or one that uses itself, as a step of its own.
#[test]
fn walking_the_graph_plans_the_steps_the_run_lists() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
  - { kind: agent_task, id: plan, name: Plan }
  - kind: loop
    id: fix
    name: Fix
    on_exhausted: go_to_fallback_step
    fallback: { kind: comment_on_issue, id: rescue, name: Rescue }
    steps:
      - { kind: agent_task, id: patch, name: Patch }
      - { kind: shell_command, id: test, name: Test, command: cargo test }
  - { kind: composite, id: first, name: First, uses: pair }
  - { kind: composite, id: second, name: Second, uses: pair }
  - { kind: composite, id: missing, name: Missing, uses: nowhere }
  - kind: loop
    id: ask
    name: Ask
    on_exhausted: ask_approval
    steps:
      - { kind: shell_command, id: poll, name: Poll, command: \"true\" }
  - { kind: module_step, id: notify, name: Notify, uses: acme.chat/post }
",
        &[(
            "pair",
            "id: pair
name: Pair
nodes:
  - { kind: agent_task, id: look, name: Look }
  - kind: loop
    id: again
    name: Again
    steps:
      - { kind: approval_gate, id: check, name: Check }
",
        )],
    );
    assert_eq!(graph.problems(), []);
    assert_eq!(
        planned(&graph),
        [
            "plan",
            "fix/patch",
            "fix/test",
            "first/look",
            "first/again/check",
            "second/look",
            "second/again/check",
            "missing",
            "ask/poll",
            "notify",
        ]
    );
    let kinds: Vec<String> = graph
        .planned_steps()
        .iter()
        .map(|node| node.step().unwrap().step_kind().unwrap().to_string())
        .collect();
    assert_eq!(
        kinds,
        [
            "agent_task",
            "agent_task",
            "shell_command",
            "agent_task",
            "approval_gate",
            "agent_task",
            "approval_gate",
            "composite",
            "shell_command",
            "acme.chat/post",
        ]
    );
    // The handlers for a loop that runs out are in the graph, off the straight way through.
    let gate = graph
        .node_at(&"ask/ask_exhausted".parse().unwrap())
        .unwrap();
    assert_eq!(
        graph.node(gate).step(),
        Some(&WorkflowNodeDef::ApprovalGate(loop_exhausted_gate(
            match &graph.region(graph.node(gate).region.unwrap()).kind {
                RegionKind::Loop { def, .. } => def,
                RegionKind::Composite { .. } => panic!("the gate is in its loop"),
            }
        )))
    );
    assert!(graph.node_at(&"fix/rescue".parse().unwrap()).is_some());
}

/// From any step, walking the graph gives the steps a run there will definitely reach: the rest of
/// its loop's attempt and what comes after the loop, but never a loop's fallback step until the
/// run is in it (BRUK-169).
#[test]
fn walking_from_a_step_gives_what_a_run_there_will_definitely_reach() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
  - { kind: agent_task, id: plan, name: Plan }
  - kind: loop
    id: fix
    name: Fix
    on_exhausted: go_to_fallback_step
    fallback: { kind: composite, id: rescue, name: Rescue, uses: pair }
    steps:
      - { kind: agent_task, id: patch, name: Patch }
      - { kind: composite, id: review, name: Review, uses: pair }
      - { kind: shell_command, id: test, name: Test, command: cargo test }
  - { kind: approval_gate, id: ship, name: Ship }
",
        &[(
            "pair",
            "id: pair
name: Pair
nodes:
  - { kind: agent_task, id: look, name: Look }
  - { kind: shell_command, id: note, name: Note, command: \"true\" }
",
        )],
    );
    assert_eq!(graph.problems(), []);
    let at = |path: &str| graph.node_at(&path.parse().unwrap()).unwrap();
    let from = |path: &str| paths(&graph, graph.walk_from(at(path)));
    let regions = |ids: Vec<RegionId>| -> Vec<String> {
        ids.into_iter()
            .map(|id| graph.region(id).path.to_string())
            .collect()
    };

    assert_eq!(paths(&graph, graph.walk()), from("plan"));
    assert_eq!(
        from("plan"),
        [
            "plan",
            "fix/patch",
            "fix/review/look",
            "fix/review/note",
            "fix/test",
            "fix",
            "ship",
        ]
    );
    // Further on in an attempt, the steps before are behind it.
    assert_eq!(from("fix/test"), ["fix/test", "fix", "ship"]);
    assert_eq!(
        from("fix/review/note"),
        ["fix/review/note", "fix/test", "fix", "ship"]
    );
    // In the fallback step, the run fails once it is over.
    assert_eq!(
        from("fix/rescue/look"),
        ["fix/rescue/look", "fix/rescue/note"]
    );

    // Only the loop's own steps are its attempt's; a composite's in it and what comes once an
    // attempt is over aren't.
    let fix = graph.node(at("fix/patch")).region;
    assert_eq!(graph.attempt_loop(at("fix/patch")), fix);
    assert_eq!(graph.attempt_loop(at("fix/test")), fix);
    for path in ["plan", "fix/review/look", "fix", "fix/rescue/look", "ship"] {
        assert_eq!(graph.attempt_loop(at(path)), None, "{path}");
    }

    assert_eq!(
        regions(graph.regions_around(at("plan"))),
        Vec::<String>::new()
    );
    assert_eq!(
        regions(graph.regions_around(at("fix/rescue/note"))),
        ["fix", "fix/rescue"]
    );
    assert_eq!(
        regions(graph.fallback_loops(at("fix/rescue/note"))),
        ["fix"]
    );
    for path in ["fix/test", "fix/review/look", "fix", "ship"] {
        assert!(graph.fallback_loops(at(path)).is_empty(), "{path}");
    }
}

#[test]
fn a_composite_that_uses_itself_stays_a_step_and_keeps_the_workflow_from_running() {
    let (catalog, workflow) = catalog_with(
        "id: wf
name: Wf
nodes:
  - { kind: shell_command, id: build, name: Build, command: make }
  - { kind: composite, id: outer, name: Outer, uses: ping }
",
        &[
            (
                "ping",
                "id: ping\nname: Ping\nnodes:\n  - { kind: composite, id: to_pong, name: To pong, uses: pong }\n",
            ),
            (
                "pong",
                "id: pong\nname: Pong\nnodes:\n  - { kind: shell_command, id: hit, name: Hit, command: \"true\" }\n  - { kind: composite, id: back, name: Back, uses: ping }\n",
            ),
        ],
    );
    let graph = WorkflowGraph::compile(&workflow, &catalog);
    let cycle = GraphProblem::CompositeCycle {
        step: "outer".to_owned(),
        chain: "project/ping → project/pong → project/ping".to_owned(),
    };
    assert_eq!(graph.problems(), std::slice::from_ref(&cycle));
    assert_eq!(graph.refusal(), Some(&cycle));
    assert_eq!(
        cycle.to_string(),
        "its composites use themselves (project/ping → project/pong → project/ping)"
    );
    assert_eq!(cycle.severity(), DiagnosticSeverity::Error);
    assert_eq!(cycle.step(), Some("outer"));
    // The run view still lists what it would have run, the composite step that uses itself
    // among them.
    assert_eq!(
        planned(&graph),
        ["build", "outer/to_pong/hit", "outer/to_pong/back"]
    );

    // On its own, a composite starts the chain.
    let pong = catalog.resolve_composite("pong").unwrap();
    let graph = WorkflowGraph::compile_composite(pong, &catalog);
    assert_eq!(
        messages(&graph),
        ["its composites use themselves (project/pong → project/ping → project/pong)"]
    );
}

#[test]
fn step_ids_that_arent_identifiers_or_are_used_twice_keep_the_workflow_from_running() {
    let workflow: WorkflowDef = serde_json::from_value(serde_json::json!({
        "id": "wf",
        "name": "Wf",
        "nodes": [
            { "kind": "shell_command", "id": "a/../../x", "name": "Escape", "command": "true" },
            { "kind": "loop", "id": "Loop", "name": "Loop", "steps": [
                { "kind": "shell_command", "id": "build", "name": "Build", "command": "true" },
            ] },
            { "kind": "shell_command", "id": "build", "name": "Build again", "command": "true" },
            { "kind": "composite", "id": "fix", "name": "Fix", "uses": "fix-until-tests-pass" },
        ],
    }))
    .unwrap();
    let graph = WorkflowGraph::compile(&workflow, &BrukCatalog::builtin_only());
    assert_eq!(
        graph.problems(),
        [
            GraphProblem::InvalidStepId {
                step: "a/../../x".to_owned(),
                id: "a/../../x".to_owned(),
            },
            GraphProblem::InvalidStepId {
                step: "Loop".to_owned(),
                id: "Loop".to_owned(),
            },
            GraphProblem::DuplicateStepId {
                step: "build".to_owned(),
                id: "build".to_owned(),
            },
        ]
    );
    assert_eq!(
        messages(&graph),
        [
            "invalid step id 'a/../../x': expected lowercase letters, digits, '-' or '_'",
            "invalid step id 'Loop': expected lowercase letters, digits, '-' or '_'",
            "more than one step has the id 'build': each step needs one of its own",
        ]
    );
    assert_eq!(graph.refusal(), graph.problems().first());
    // The composite's `fix_loop` is in a template scope of its own, so it doesn't clash with the
    // workflow's, and the composite step that runs it is a step like any other.
    assert!(
        graph
            .node_at(&"fix/fix_loop/implement".parse().unwrap())
            .is_some()
    );
}

/// What's wrong with a composite's steps is its own, which its graph says, but a step id that
/// would clash in a run keeps a workflow that uses it from running.
#[test]
fn a_used_composites_problems_are_its_own_but_still_keep_a_run_from_starting() {
    let (catalog, workflow) = catalog_with(
        "id: wf\nname: Wf\nnodes:\n  - { kind: composite, id: fix, name: Fix, uses: twice }\n",
        &[(
            "twice",
            "id: twice
name: Twice
nodes:
  - kind: loop
    id: lp
    name: Lp
    repeat: fixed_count
    on_exhausted: go_to_fallback_step
    fallback: { kind: comment_on_issue, id: rescue, name: Rescue }
    steps:
      - { kind: shell_command, id: work, name: Work, command: \"true\" }
  - { kind: shell_command, id: work, name: Work again, command: \"true\" }
",
        )],
    );
    let graph = WorkflowGraph::compile(&workflow, &catalog);
    assert_eq!(graph.problems(), []);
    assert_eq!(
        graph.refusal(),
        Some(&GraphProblem::DuplicateStepId {
            step: "fix".to_owned(),
            id: "work".to_owned(),
        })
    );
    let twice = catalog.resolve_composite("twice").unwrap();
    assert_eq!(
        messages(&WorkflowGraph::compile_composite(twice, &catalog)),
        [
            "more than one step has the id 'work': each step needs one of its own",
            "step 'Rescue' never runs: loop 'Lp' repeats a fixed number of times, so it never runs out of attempts",
        ]
    );
}

/// How a loop goes on once its last step is done, for each way it can end: another attempt, on
/// after it, or what it does once it runs out of attempts.
#[test]
fn a_loops_check_goes_back_on_or_to_what_it_does_once_out_of_attempts() {
    let loop_edges = |settings: &str| {
        let graph = compile(
            &format!(
                "id: wf
name: Wf
nodes:
  - kind: loop
    id: lp
    name: Lp
{settings}
    fallback: {{ kind: comment_on_issue, id: rescue, name: Rescue }}
    steps:
      - {{ kind: shell_command, id: work, name: Work, command: \"true\" }}
  - {{ kind: approval_gate, id: after, name: After }}
"
            ),
            &[],
        );
        (edges(&graph), messages(&graph))
    };

    let (fails, problems) = loop_edges("    on_exhausted: fail_run");
    assert_eq!(
        fails,
        [
            "lp/work -Next-> lp",
            "lp -LoopBack-> lp/work",
            "lp -LoopExit-> after",
            "after -Approve-> end:ok",
        ]
    );
    // A fallback it never goes to isn't part of what runs.
    assert_eq!(problems, Vec::<String>::new());

    let (continues, _) = loop_edges("    on_exhausted: continue_next");
    assert_eq!(
        continues,
        [
            "lp/work -Next-> lp",
            "lp -LoopBack-> lp/work",
            "lp -LoopExit-> after",
            "lp -Failure-> after",
            "after -Approve-> end:ok",
        ]
    );

    let (asks, _) = loop_edges("    on_exhausted: ask_approval\n    max_attempts: 2");
    assert_eq!(
        asks,
        [
            "lp/work -Next-> lp",
            "lp -LoopBack-> lp/work",
            "lp -Failure-> lp/lp_exhausted",
            "lp -LoopExit-> after",
            "lp/lp_exhausted -Approve-> after",
            "after -Approve-> end:ok",
        ]
    );

    let (falls_back, _) = loop_edges("    on_exhausted: go_to_fallback_step\n    max_attempts: 1");
    assert_eq!(
        falls_back,
        [
            "lp/work -Next-> lp",
            "lp -Failure-> lp/rescue",
            "lp -LoopExit-> after",
            "lp/rescue -Next-> end:failed",
            "after -Approve-> end:ok",
        ]
    );

    // A loop of a fixed count passes at its last attempt, so it never goes to its fallback step,
    // which never runs.
    let (fixed, problems) =
        loop_edges("    repeat: fixed_count\n    on_exhausted: go_to_fallback_step");
    assert_eq!(
        fixed,
        [
            "lp/work -Next-> lp",
            "lp -LoopBack-> lp/work",
            "lp -LoopExit-> after",
            "lp/rescue -Next-> end:failed",
            "after -Approve-> end:ok",
        ]
    );
    assert_eq!(
        problems,
        [
            "step 'Rescue' never runs: loop 'Lp' repeats a fixed number of times, so it never runs out of attempts"
        ]
    );
}

#[test]
fn a_step_nothing_leads_to_never_runs() {
    let mut graph = compile(
        "id: wf
name: Wf
nodes:
  - { kind: shell_command, id: one, name: One, command: \"true\" }
  - { kind: shell_command, id: two, name: Two, command: \"true\" }
  - { kind: shell_command, id: three, name: Three, command: \"true\" }
",
        &[],
    );
    assert_eq!(graph.never_run(&BTreeMap::new()), []);
    // As a `fail` step will leave the steps after it (BRUK-170).
    graph.edges.retain(|edge| edge.from != NodeId(0));
    assert_eq!(
        graph
            .never_run(&BTreeMap::new())
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "step 'Two' never runs: nothing in the workflow leads to it",
            "step 'Three' never runs: nothing in the workflow leads to it",
        ]
    );
    assert_eq!(planned(&graph), ["one"]);
}

/// A step output is read where it may be missing when the step that gives it doesn't always run
/// first: it comes later, later in the loop both are in, after a composite that reads it, or only
/// once a loop runs out of attempts.
#[test]
fn a_step_output_read_before_its_step_always_runs_may_be_missing() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
  - { kind: agent_task, id: plan, name: Plan, prompt: \"{{ steps.review.output }} {{ steps.plan.output }}\" }
  - kind: loop
    id: fix
    name: Fix
    on_exhausted: ask_approval
    steps:
      - kind: agent_task
        id: patch
        name: Patch
        prompt: \"{{ steps.test.stderr }} {{ loop.previous.test.stderr }} {{ steps.plan.output }}\"
      - { kind: shell_command, id: test, name: Test, command: cargo test }
  - kind: composite
    id: check
    name: Check
    uses: checks
    with: { notes: \"{{ steps.review.output }} {{ steps.test.stdout }}\" }
  - kind: agent_task
    id: review
    name: Review
    prompt: \"{{ steps.test.stdout }} {{ steps.fix_exhausted.output }} {{ steps.check.report }}\"
",
        &[(
            "checks",
            "id: checks
name: Checks
inputs: { notes: { required: false } }
outputs: { report: \"{{ steps.lint.stdout }}\" }
nodes:
  - { kind: shell_command, id: lint, name: Lint, command: \"true\" }
",
        )],
    );
    let may_be_missing = |reader: &str, expression: &str, step: &str| {
        GraphProblem::Output(StepOutputProblem::NotYetRun {
            reader: format!("step '{reader}'"),
            expression: expression.to_owned(),
            step: step.to_owned(),
        })
    };
    assert_eq!(
        graph.problems(),
        [
            may_be_missing("Plan", "steps.review.output", "Review"),
            may_be_missing("Plan", "steps.plan.output", "Plan"),
            may_be_missing("Patch", "steps.test.stderr", "Test"),
            may_be_missing("Check", "steps.review.output", "Review"),
            may_be_missing("Review", "steps.fix_exhausted.output", "Fix exhausted"),
        ]
    );
    assert_eq!(
        graph.problems()[2].to_string(),
        "step 'Patch' reads '{{ steps.test.stderr }}' where it may be missing: step 'Test' doesn't always run before it"
    );
    // They're warnings: the workflow runs.
    assert_eq!(graph.refusal(), None);
    assert!(graph.problems().iter().all(|problem| problem.severity()
        == DiagnosticSeverity::Warning
        && problem.step().is_none()));
}

/// A composite's outputs are read once its steps are done, so one read from its fallback step,
/// which runs only once its loop runs out of attempts (and the run then fails), may be missing.
#[test]
fn a_composites_outputs_read_where_they_may_be_missing() {
    let (catalog, _) = catalog_with(
        "id: wf\nname: Wf\nnodes:\n  - { kind: composite, id: fix, name: Fix, uses: retry }\n",
        &[(
            "retry",
            "id: retry
name: Retry
outputs:
  log: \"{{ steps.test.stdout }}\"
  report: \"{{ steps.report.output }}\"
  outer: \"{{ steps.plan.output }}\"
nodes:
  - kind: loop
    id: lp
    name: Lp
    on_exhausted: go_to_fallback_step
    fallback: { kind: comment_on_issue, id: report, name: Report, body: \"{{ steps.test.stderr }}\" }
    steps:
      - { kind: shell_command, id: test, name: Test, command: \"true\" }
",
        )],
    );
    let retry = catalog.resolve_composite("retry").unwrap();
    let graph = WorkflowGraph::compile_composite(retry, &catalog);
    assert_eq!(
        messages(&graph),
        [
            "output 'report' reads '{{ steps.report.output }}' where it may be missing: step 'Report' doesn't always run before it"
        ]
    );
}

#[test]
fn a_module_steps_outputs_are_checked_against_what_its_type_declares() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
  - { kind: comment_on_issue, id: early, name: Early, body: \"{{ steps.post.message_id }}\" }
  - { kind: module_step, id: post, name: Post, uses: acme.chat/post }
  - { kind: comment_on_issue, id: note, name: Note, body: \"{{ steps.post.mesage_id }} {{ steps.post.message_id }}\" }
",
        &[],
    );
    // Only the module knows what its step type gives, so any name counts but where it may be
    // missing.
    assert_eq!(
        messages(&graph),
        [
            "step 'Early' reads '{{ steps.post.message_id }}' where it may be missing: step 'Post' doesn't always run before it"
        ]
    );
    let declared = BTreeMap::from([("acme.chat/post".to_owned(), vec!["message_id".to_owned()])]);
    assert_eq!(
        graph
            .module_step_output_problems(&declared)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "step 'Note' reads '{{ steps.post.mesage_id }}', which step 'Post' doesn't give: it gives output, stdout, stderr, exit_code and message_id"
        ]
    );
}

/// The diagram's items, each as one line: a step by its path, a block as `[kind path: …]` with
/// its rows, and a loop's `passes when` and what it does once out of attempts.
fn draw(items: &[DiagramItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            DiagramItem::Step(step) => step.path.to_string(),
            DiagramItem::Block(block) => {
                let rows: Vec<String> = block.rows.iter().map(|row| draw(row).join(", ")).collect();
                let mut drawn = match &block.kind {
                    BlockKind::Loop {
                        max_attempts,
                        passes_when,
                        ..
                    } => format!(
                        "[loop {} max {max_attempts}, passes when {}: {}",
                        block.path,
                        passes_when.as_deref().unwrap_or("-"),
                        rows.join(" | ")
                    ),
                    BlockKind::Composite { uses } => {
                        format!(
                            "[composite {} uses {uses}: {}",
                            block.path,
                            rows.join(" | ")
                        )
                    }
                };
                if let Some(handler) = &block.on_failure {
                    drawn.push_str(&format!(
                        "; on failure {} then {:?}",
                        draw(&handler.steps).join(", "),
                        handler.then
                    ));
                }
                drawn.push(']');
                drawn
            }
        })
        .collect()
}

/// The steps a run going straight through the diagram reaches, in order: every step but those of
/// the failure handlers.
fn straight_through(items: &[DiagramItem]) -> Vec<String> {
    items
        .iter()
        .flat_map(|item| match item {
            DiagramItem::Step(step) => vec![step.path.to_string()],
            DiagramItem::Block(block) => block
                .rows
                .iter()
                .flat_map(|row| straight_through(row))
                .collect(),
        })
        .collect()
}

/// The fix-issue workflow's diagram, from its graph (BRUK-168): its composites and the loop in
/// one of them as blocks with their steps inside, the loop's fallback step as what runs once it
/// runs out of attempts, each step with its title, kind and who runs it.
#[test]
fn the_fix_issue_workflow_draws_its_composites_and_loop_as_blocks() {
    let catalog = BrukCatalog::builtin_only();
    let workflow = catalog.resolve_workflow("fix-issue").unwrap();
    let diagram = WorkflowGraph::compile(workflow, &catalog).diagram();

    assert_eq!(
        draw(&diagram.items),
        [
            "read_plan",
            "[composite fix_loop uses fix-until-tests-pass: [loop fix_loop/fix_loop max 5, passes \
             when steps.run_tests.exit_code = 0: fix_loop/fix_loop/implement, \
             fix_loop/fix_loop/run_tests; on failure fix_loop/fix_loop/report_failure then Fail]]",
            "[composite review_pr uses review-and-open-pr: review_pr/review_gate, review_pr/open_pr]",
        ]
    );
    let DiagramItem::Step(read_plan) = &diagram.items[0] else {
        panic!("a step");
    };
    assert_eq!(read_plan.title, "Read issue & plan");
    assert_eq!(read_plan.step_kind, "agent_task");
    assert_eq!(read_plan.actor_badge, "planner");
    let DiagramItem::Block(fix_loop) = &diagram.items[1] else {
        panic!("a block");
    };
    assert_eq!(fix_loop.title, "Fix until tests pass");
}

/// Every built-in workflow draws each step a run plans once, in the order it plans them, and
/// keeps its failure handlers' steps out of the way (BRUK-168).
#[test]
fn every_built_in_workflow_draws_the_steps_a_run_plans_in_order() {
    let catalog = BrukCatalog::builtin_only();
    for workflow in catalog.effective_workflows() {
        let graph = WorkflowGraph::compile(workflow, &catalog);
        assert_eq!(
            straight_through(&graph.diagram().items),
            planned(&graph),
            "{}",
            workflow.id
        );
    }
}

/// A loop's block says when an attempt passes and what happens once it runs out of attempts: its
/// fallback step and then the run fails, its gate and then the run goes on, the run going on at
/// once, or nothing for a loop that fails the run or never runs out (BRUK-168).
#[test]
fn a_loops_block_says_when_an_attempt_passes_and_what_happens_once_it_runs_out() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
  - kind: loop
    id: rescue
    name: Rescue
    max_attempts: 2
    on_exhausted: go_to_fallback_step
    fallback: { kind: comment_on_issue, id: report, name: Report, body: Ran out }
    exit_conditions:
      - { step: test, field: exit_code, operator: equals, expected: \"0\" }
      - { step: test, field: stdout, operator: contains, expected: ok }
    steps:
      - { kind: shell_command, id: test, name: Test, command: cargo test }
  - kind: loop
    id: ask
    name: Ask
    on_exhausted: ask_approval
    steps:
      - { kind: shell_command, id: poll, name: Poll, command: \"true\" }
  - kind: loop
    id: go_on
    name: Go on
    on_exhausted: continue_next
    steps:
      - { kind: shell_command, id: try_it, name: Try it, command: \"true\" }
  - kind: loop
    id: give_up
    name: Give up
    steps:
      - { kind: shell_command, id: once, name: Once, command: \"true\" }
  - kind: loop
    id: thrice
    name: Thrice
    repeat: fixed_count
    max_attempts: 3
    on_exhausted: continue_next
    steps:
      - { kind: shell_command, id: again, name: Again, command: \"true\" }
",
        &[],
    );
    assert_eq!(
        draw(&graph.diagram().items),
        [
            "[loop rescue max 2, passes when steps.test.exit_code = 0 && steps.test.stdout ~ ok: \
             rescue/test; on failure rescue/report then Fail]",
            "[loop ask max 3, passes when its last step succeeds: ask/poll; on failure \
             ask/ask_exhausted then Continue]",
            "[loop go_on max 3, passes when its last step succeeds: go_on/try_it; on failure  then \
             Continue]",
            "[loop give_up max 3, passes when its last step succeeds: give_up/once]",
            "[loop thrice max 3, passes when -: thrice/again]",
        ]
    );
}

/// A loop inside a loop, and a loop inside a composite inside a loop, draw as blocks inside their
/// blocks; a composite the catalog doesn't have, as a step (BRUK-168).
#[test]
fn blocks_draw_inside_the_blocks_they_are_in() {
    let graph = compile(
        "id: wf
name: Wf
nodes:
  - kind: loop
    id: outer
    name: Outer
    steps:
      - { kind: shell_command, id: first, name: First, command: \"true\" }
      - kind: loop
        id: inner
        name: Inner
        max_attempts: 2
        steps:
          - { kind: shell_command, id: deep, name: Deep, command: \"true\" }
      - { kind: composite, id: pair, name: Pair, uses: pair }
  - { kind: composite, id: missing, name: Missing, uses: nowhere }
",
        &[(
            "pair",
            "id: pair
name: Pair
nodes:
  - kind: loop
    id: again
    name: Again
    steps:
      - { kind: approval_gate, id: check, name: Check, prompt: Ok? }
",
        )],
    );
    assert_eq!(
        draw(&graph.diagram().items),
        [
            "[loop outer max 3, passes when its last step succeeds: outer/first, [loop outer/inner \
             max 2, passes when its last step succeeds: outer/inner/deep], [composite outer/pair \
             uses pair: [loop outer/pair/again max 3, passes when its last step succeeds: \
             outer/pair/again/check]]]",
            "missing",
        ]
    );
    let DiagramItem::Step(missing) = &graph.diagram().items[1] else {
        panic!("a step");
    };
    assert_eq!(missing.actor_badge, "Composite · nowhere");
}

/// A diagram is saved with a run, and reads back as it was.
#[test]
fn a_diagram_reads_back_as_it_was_saved() {
    let catalog = BrukCatalog::builtin_only();
    let workflow = catalog.resolve_workflow("fix-issue").unwrap();
    let diagram = WorkflowGraph::compile(workflow, &catalog).diagram();
    let saved = serde_json::to_string(&diagram).unwrap();
    assert_eq!(
        serde_json::from_str::<WorkflowDiagram>(&saved).unwrap(),
        diagram
    );
    assert!(!diagram.is_empty());
    assert!(WorkflowDiagram::default().is_empty());
}

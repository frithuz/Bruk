use std::collections::BTreeMap;

use super::*;
use crate::definitions::{
    BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BRUK_WORKFLOWS_SUBDIR, BrukCatalog,
    DiagnosticSeverity, WorkflowDef,
};
use crate::graph::checks::lane_writer;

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
                EdgeTarget::LaneEnd { join, failed } => format!(
                    "{}:{}",
                    graph.node(join).path,
                    if failed { "lane-failed" } else { "lane-done" }
                ),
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

/// The fix-issue workflow, through its composite and its review loop: its steps under the composite
/// step and the loops that run them, the loops' checks, and the edges a run takes between them.
#[test]
fn the_fix_issue_workflow_compiles_into_its_steps_loops_and_composite() {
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
            "fix_loop/report_failure",
            "review_loop/polish",
            "review_loop/review_gate",
            "review_loop",
            "report_review",
            "open_pr",
        ]
    );
    // A failure in a loop's attempt goes on in it; the loop's own, once it runs out of attempts,
    // goes to its `on_failure:`, which fails the run once it's done (`then: fail`). Request
    // Changes fails the review gate, last in its loop, so its loop judges the attempt (BRUK-172).
    assert_eq!(
        edges(&graph),
        [
            "read_plan -Next-> fix_loop/fix_loop/implement",
            "read_plan -Failure-> end:failed",
            "fix_loop/fix_loop/implement -Next-> fix_loop/fix_loop/run_tests",
            "fix_loop/fix_loop/implement -Failure-> fix_loop/fix_loop/run_tests",
            "fix_loop/fix_loop/run_tests -Next-> fix_loop/fix_loop",
            "fix_loop/fix_loop/run_tests -Failure-> fix_loop/fix_loop",
            "fix_loop/fix_loop -LoopBack-> fix_loop/fix_loop/implement",
            "fix_loop/fix_loop -Failure-> fix_loop/report_failure",
            "fix_loop/fix_loop -LoopExit-> review_loop/polish",
            "fix_loop/report_failure -Next-> end:failed",
            "fix_loop/report_failure -Failure-> end:failed",
            "review_loop/polish -Next-> review_loop/review_gate",
            "review_loop/polish -Failure-> review_loop/review_gate",
            "review_loop/review_gate -Approve-> review_loop",
            "review_loop/review_gate -Failure-> review_loop",
            "review_loop -LoopBack-> review_loop/polish",
            "review_loop -Failure-> report_review",
            "review_loop -LoopExit-> open_pr",
            "report_review -Next-> end:failed",
            "report_review -Failure-> end:failed",
            "open_pr -Next-> end:ok",
            "open_pr -Failure-> end:failed",
        ]
    );
    assert_eq!(graph.entry(), graph.node_at(&"read_plan".parse().unwrap()));

    // The composite is a region with a template scope of its own, and the fix loop a region in it;
    // the review loop is one at the top. Each loop's `on_failure:` is one beside it.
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
                    RegionKind::Handler { .. } => "handler",
                    RegionKind::Branch { .. } => "branch",
                    RegionKind::Case { .. } => "case",
                    RegionKind::Parallel { .. } => "parallel",
                    RegionKind::Lane { .. } => "lane",
                    RegionKind::ConflictHandler => "conflict handler",
                    RegionKind::PickHandler => "pick handler",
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
            (
                "fix_loop/fix_loop".to_owned(),
                Some("fix_loop".to_owned()),
                "handler"
            ),
            ("review_loop".to_owned(), None, "loop"),
            ("review_loop".to_owned(), None, "handler"),
        ]
    );
    assert_eq!(
        graph.handler_of(Handles::Region(RegionId(1))),
        Some(RegionId(2))
    );
    assert_eq!(
        graph.region(RegionId(2)).kind,
        RegionKind::Handler {
            then: HandlerThen::Fail,
            handles: Handles::Region(RegionId(1)),
        }
    );
    assert_eq!(
        graph.handler_of(Handles::Region(RegionId(3))),
        Some(RegionId(4))
    );
    let report = graph
        .node_at(&"fix_loop/report_failure".parse().unwrap())
        .unwrap();
    assert_eq!(graph.node(report).region, Some(RegionId(2)));
    assert_eq!(graph.node(report).scope, Some(RegionId(0)));
    let run_tests = graph
        .node_at(&"fix_loop/fix_loop/run_tests".parse().unwrap())
        .unwrap();
    let node = graph.node(run_tests);
    assert_eq!(node.region, Some(RegionId(1)));
    assert_eq!(node.scope, Some(RegionId(0)));
    assert!(graph.is_in(run_tests, RegionId(0)));
    assert!(!graph.is_in(run_tests, RegionId(3)));
    assert_eq!(graph.node(NodeId(0)).scope, None);
    let RegionKind::Loop { def, check } = &graph.region(RegionId(1)).kind else {
        panic!("a loop");
    };
    assert_eq!(graph.node(*check).kind, NodeKind::LoopCheck(RegionId(1)));
    assert_eq!(def.max_attempts, 5);
    assert!(def.steps.is_empty() && def.on_failure.is_none());
    let review_gate = graph
        .node_at(&"review_loop/review_gate".parse().unwrap())
        .unwrap();
    assert_eq!(graph.attempt_loop(review_gate), Some(RegionId(3)));
    assert_eq!(graph.node(review_gate).scope, None);
    let RegionKind::Loop { def, .. } = &graph.region(RegionId(3)).kind else {
        panic!("a loop");
    };
    assert_eq!(def.max_attempts, 3);
    assert!(def.pass_previous_outputs && !def.discard_file_changes);
    assert_eq!(def.exit_conditions.len(), 1);
    assert_eq!(def.exit_conditions[0].step, "review_gate");

    // Walking it straight through visits the steps the run view plans, each loop's once, and not
    // their `on_failure:` steps.
    assert_eq!(
        planned(&graph),
        [
            "read_plan",
            "fix_loop/fix_loop/implement",
            "fix_loop/fix_loop/run_tests",
            "review_loop/polish",
            "review_loop/review_gate",
            "open_pr",
        ]
    );
    assert_eq!(
        paths(&graph, graph.walk()),
        [
            "read_plan",
            "fix_loop/fix_loop/implement",
            "fix_loop/fix_loop/run_tests",
            "fix_loop/fix_loop",
            "review_loop/polish",
            "review_loop/review_gate",
            "review_loop",
            "open_pr",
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
steps:
  - { kind: agent_task, id: plan, name: Plan }
  - kind: loop
    id: fix
    name: Fix
    steps:
      - { kind: agent_task, id: patch, name: Patch }
      - { kind: shell_command, id: test, name: Test, command: cargo test }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: rescue, name: Rescue }
  - { kind: composite, id: first, name: First, uses: pair }
  - { kind: composite, id: second, name: Second, uses: pair }
  - { kind: composite, id: missing, name: Missing, uses: nowhere }
  - kind: loop
    id: ask
    name: Ask
    steps:
      - { kind: shell_command, id: poll, name: Poll, command: \"true\" }
  - { kind: module_step, id: notify, name: Notify, uses: acme.chat/post }
",
        &[(
            "pair",
            "id: pair
name: Pair
steps:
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
    // A loop's `on_failure:` is in the graph, beside it and off the straight way through.
    let rescue = graph.node_at(&"rescue".parse().unwrap()).unwrap();
    assert!(matches!(
        graph.region(graph.node(rescue).region.unwrap()).kind,
        RegionKind::Handler { .. }
    ));
}

/// From any step, walking the graph gives the steps a run there will definitely reach: the rest of
/// its loop's attempt and what comes after the loop, but never an `on_failure:` handler's steps
/// until the run is in it (BRUK-169), and from there on where the run goes once it's done
/// (BRUK-170).
#[test]
fn walking_from_a_step_gives_what_a_run_there_will_definitely_reach() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: agent_task
    id: plan
    name: Plan
    on_failure:
      steps:
        - { kind: agent_task, id: replan, name: Replan }
      then: continue
  - kind: loop
    id: fix
    name: Fix
    steps:
      - { kind: agent_task, id: patch, name: Patch }
      - { kind: composite, id: review, name: Review, uses: pair }
      - { kind: shell_command, id: test, name: Test, command: cargo test }
    on_failure:
      steps:
        - { kind: composite, id: rescue, name: Rescue, uses: pair }
  - { kind: approval_gate, id: ship, name: Ship }
",
        &[(
            "pair",
            "id: pair
name: Pair
steps:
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
    // In the loop's `on_failure:`, the run fails once it is over (`then: fail`).
    assert_eq!(from("rescue/look"), ["rescue/look", "rescue/note"]);
    // In the plan's, it goes on after the plan (`then: continue`).
    assert_eq!(
        from("replan"),
        [
            "replan",
            "fix/patch",
            "fix/review/look",
            "fix/review/note",
            "fix/test",
            "fix",
            "ship",
        ]
    );

    // Only the loop's own steps are its attempt's; a composite's in it and what comes once an
    // attempt is over aren't.
    let fix = graph.node(at("fix/patch")).region;
    assert_eq!(graph.attempt_loop(at("fix/patch")), fix);
    assert_eq!(graph.attempt_loop(at("fix/test")), fix);
    for path in [
        "plan",
        "replan",
        "fix/review/look",
        "fix",
        "rescue/look",
        "ship",
    ] {
        assert_eq!(graph.attempt_loop(at(path)), None, "{path}");
    }

    assert_eq!(
        regions(graph.regions_around(at("plan"))),
        Vec::<String>::new()
    );
    // A handler's region is at the path of what it handles; its steps are beside it.
    let handler = graph.handler_of(Handles::Region(fix.unwrap())).unwrap();
    assert_eq!(
        graph.regions_around(at("rescue/note")),
        [handler, graph.node(at("rescue/note")).region.unwrap()]
    );
    assert_eq!(regions(vec![handler]), ["fix"]);
    assert_eq!(graph.handled_name(Handles::Node(at("plan"))), "Plan");
    assert_eq!(graph.handled_name(Handles::Region(fix.unwrap())), "Fix");
    assert_eq!(graph.handler_of(Handles::Node(at("ship"))), None);
}

#[test]
fn a_composite_that_uses_itself_stays_a_step_and_keeps_the_workflow_from_running() {
    let (catalog, workflow) = catalog_with(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: build, name: Build, command: make }
  - { kind: composite, id: outer, name: Outer, uses: ping }
",
        &[
            (
                "ping",
                "id: ping\nname: Ping\nsteps:\n  - { kind: composite, id: to_pong, name: To pong, uses: pong }\n",
            ),
            (
                "pong",
                "id: pong\nname: Pong\nsteps:\n  - { kind: shell_command, id: hit, name: Hit, command: \"true\" }\n  - { kind: composite, id: back, name: Back, uses: ping }\n",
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
        "steps": [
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
        "id: wf\nname: Wf\nsteps:\n  - { kind: composite, id: fix, name: Fix, uses: twice }\n",
        &[(
            "twice",
            "id: twice
name: Twice
steps:
  - kind: loop
    id: lp
    name: Lp
    repeat: fixed_count
    steps:
      - { kind: shell_command, id: work, name: Work, command: \"true\" }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: rescue, name: Rescue }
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
/// after it, or failing once it runs out of attempts (BRUK-170): to its `on_failure:`, after
/// which the run fails or goes on after it, or with none, the run's failed end. A failure among
/// its steps goes on in the attempt.
#[test]
fn a_loops_check_goes_back_on_or_fails_once_out_of_attempts() {
    let loop_edges = |settings: &str| {
        let graph = compile(
            &format!(
                "id: wf
name: Wf
steps:
  - kind: loop
    id: lp
    name: Lp
{settings}
    steps:
      - {{ kind: shell_command, id: work, name: Work, command: \"true\" }}
  - {{ kind: approval_gate, id: after, name: After }}
"
            ),
            &[],
        );
        (edges(&graph), messages(&graph))
    };
    let handler = |then: &str| {
        format!(
            "    on_failure:\n      steps:\n        - {{ kind: comment_on_issue, id: rescue, name: Rescue }}\n{then}"
        )
    };

    let (fails, problems) = loop_edges("    max_attempts: 2");
    assert_eq!(
        fails,
        [
            "lp/work -Next-> lp",
            "lp/work -Failure-> lp",
            "lp -LoopBack-> lp/work",
            "lp -LoopExit-> after",
            "lp -Failure-> end:failed",
            "after -Approve-> end:ok",
            "after -Failure-> end:failed",
        ]
    );
    assert_eq!(problems, Vec::<String>::new());

    let (falls_back, _) = loop_edges(&format!("    max_attempts: 1\n{}", handler("")));
    assert_eq!(
        falls_back,
        [
            "lp/work -Next-> lp",
            "lp/work -Failure-> lp",
            "lp -Failure-> rescue",
            "lp -LoopExit-> after",
            "rescue -Next-> end:failed",
            "rescue -Failure-> end:failed",
            "after -Approve-> end:ok",
            "after -Failure-> end:failed",
        ]
    );

    let (goes_on, _) = loop_edges(&handler("      then: continue\n"));
    assert_eq!(
        goes_on,
        [
            "lp/work -Next-> lp",
            "lp/work -Failure-> lp",
            "lp -LoopBack-> lp/work",
            "lp -Failure-> rescue",
            "lp -LoopExit-> after",
            "rescue -Next-> after",
            "rescue -Failure-> end:failed",
            "after -Approve-> end:ok",
            "after -Failure-> end:failed",
        ]
    );

    // A handler with no steps goes on (or fails) at once.
    let (at_once, _) = loop_edges("    on_failure: { then: continue }");
    assert_eq!(
        at_once,
        [
            "lp/work -Next-> lp",
            "lp/work -Failure-> lp",
            "lp -LoopBack-> lp/work",
            "lp -LoopExit-> after",
            "lp -Failure-> after",
            "after -Approve-> end:ok",
            "after -Failure-> end:failed",
        ]
    );

    // A loop of a fixed count passes at its last attempt, so it never fails, and its handler
    // never runs.
    let (fixed, problems) = loop_edges(&format!("    repeat: fixed_count\n{}", handler("")));
    assert_eq!(
        fixed,
        [
            "lp/work -Next-> lp",
            "lp/work -Failure-> lp",
            "lp -LoopBack-> lp/work",
            "lp -LoopExit-> after",
            "rescue -Next-> end:failed",
            "rescue -Failure-> end:failed",
            "after -Approve-> end:ok",
            "after -Failure-> end:failed",
        ]
    );
    assert_eq!(
        problems,
        [
            "step 'Rescue' never runs: loop 'Lp' repeats a fixed number of times, so it never runs out of attempts"
        ]
    );

    // With stop conditions, it can fail all the same, and its handler runs then (BRUK-226).
    let (stopping, problems) = loop_edges(&format!(
        "    repeat: fixed_count
    stop_conditions:
      - {{ step: work, field: exit_code, operator: equals, expected: \"127\" }}
{}",
        handler("")
    ));
    assert!(
        stopping.contains(&"lp -Failure-> rescue".to_owned()),
        "{stopping:?}"
    );
    assert_eq!(problems, Vec::<String>::new());
}

/// A failure goes to the nearest `on_failure:` outwards (BRUK-170): a step's own, then its
/// composite's, then on out of the workflow. A handler step's failure goes on outwards past its
/// handler, and in a loop's attempt every failure goes on in the attempt.
#[test]
fn a_failure_goes_to_the_nearest_handler_outwards() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: composite
    id: review
    name: Review
    uses: pair
    on_failure:
      steps:
        - { kind: comment_on_issue, id: tell, name: Tell }
      then: continue
  - kind: loop
    id: fix
    name: Fix
    steps:
      - kind: composite
        id: inner
        name: Inner
        uses: pair
        on_failure:
          steps:
            - { kind: shell_command, id: tidy, name: Tidy, command: \"true\" }
      - { kind: fail, id: stop, name: Stop, message: Stopped }
  - { kind: shell_command, id: last, name: Last, command: \"true\" }
",
        &[(
            "pair",
            "id: pair
name: Pair
steps:
  - kind: agent_task
    id: look
    name: Look
    on_failure:
      steps:
        - { kind: shell_command, id: note, name: Note, command: \"true\" }
      then: fail
  - { kind: shell_command, id: check, name: Check, command: \"true\" }
",
        )],
    );
    assert_eq!(graph.problems(), []);
    assert_eq!(
        edges(&graph),
        [
            // The look step's own handler, which goes on with the failure: to the composite's.
            "review/look -Failure-> review/note",
            "review/look -Next-> review/check",
            "review/note -Next-> tell",
            "review/note -Failure-> tell",
            "review/check -Failure-> tell",
            "review/check -Next-> fix/inner/look",
            // The composite's handler goes on after it.
            "tell -Next-> fix/inner/look",
            "tell -Failure-> end:failed",
            // In the loop, the inner composite's failure goes to its handler, then on in the
            // attempt, whatever its `then:` says.
            "fix/inner/look -Failure-> fix/inner/note",
            "fix/inner/look -Next-> fix/inner/check",
            "fix/inner/note -Next-> fix/tidy",
            "fix/inner/note -Failure-> fix/tidy",
            "fix/inner/check -Failure-> fix/tidy",
            "fix/inner/check -Next-> fix/stop",
            "fix/tidy -Next-> fix/stop",
            "fix/tidy -Failure-> fix/stop",
            "fix/stop -Failure-> fix",
            "fix -LoopBack-> fix/inner/look",
            "fix -LoopExit-> last",
            "fix -Failure-> end:failed",
            "last -Next-> end:ok",
            "last -Failure-> end:failed",
        ]
    );
}

/// A step nothing leads to never runs: one after a `fail` step (BRUK-170), unless the fail
/// step's `on_failure:` goes on after it.
#[test]
fn a_step_nothing_leads_to_never_runs() {
    let workflow = |handler: &str| {
        compile(
            &format!(
                "id: wf
name: Wf
steps:
  - {{ kind: shell_command, id: one, name: One, command: \"true\" }}
  - {{ kind: fail, id: two, name: Two, message: Stop here{handler} }}
  - {{ kind: shell_command, id: three, name: Three, command: \"true\" }}
"
            ),
            &[],
        )
    };
    let graph = workflow("");
    assert_eq!(
        messages(&graph),
        ["step 'Three' never runs: nothing in the workflow leads to it"]
    );
    assert_eq!(planned(&graph), ["one", "two"]);
    assert_eq!(
        edges(&graph),
        [
            "one -Next-> two",
            "one -Failure-> end:failed",
            "two -Failure-> end:failed",
            "three -Next-> end:ok",
            "three -Failure-> end:failed",
        ]
    );

    let goes_on = workflow(", on_failure: { then: continue }");
    assert_eq!(goes_on.problems(), []);
    assert_eq!(planned(&goes_on), ["one", "two"]);
    assert!(edges(&goes_on).contains(&"two -Failure-> three".to_owned()));
}

/// A step output is read where it may be missing when the step that gives it doesn't always run
/// first: it comes later, later in the loop both are in, after a composite that reads it, or only
/// once a step or block fails.
#[test]
fn a_step_output_read_before_its_step_always_runs_may_be_missing() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - { kind: agent_task, id: plan, name: Plan, prompt: \"{{ steps.review.output }} {{ steps.plan.output }}\" }
  - kind: loop
    id: fix
    name: Fix
    steps:
      - kind: agent_task
        id: patch
        name: Patch
        prompt: \"{{ steps.test.stderr }} {{ loop.previous.test.stderr }} {{ steps.plan.output }}\"
      - { kind: shell_command, id: test, name: Test, command: cargo test }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: report, name: Report, body: \"{{ steps.test.stderr }}\" }
      then: continue
  - kind: composite
    id: check
    name: Check
    uses: checks
    with: { notes: \"{{ steps.review.output }} {{ steps.test.stdout }}\" }
  - kind: agent_task
    id: review
    name: Review
    prompt: \"{{ steps.test.stdout }} {{ steps.report.output }} {{ steps.check.report }}\"
",
        &[(
            "checks",
            "id: checks
name: Checks
inputs: { notes: { required: false } }
outputs: { report: \"{{ steps.lint.stdout }}\" }
steps:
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
            may_be_missing("Review", "steps.report.output", "Report"),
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

/// A composite's outputs are read once its steps are done, so one read from a loop's
/// `on_failure:` step, which runs only once the loop runs out of attempts (and the run then
/// fails), may be missing.
#[test]
fn a_composites_outputs_read_where_they_may_be_missing() {
    let (catalog, _) = catalog_with(
        "id: wf\nname: Wf\nsteps:\n  - { kind: composite, id: fix, name: Fix, uses: retry }\n",
        &[(
            "retry",
            "id: retry
name: Retry
outputs:
  log: \"{{ steps.test.stdout }}\"
  report: \"{{ steps.report.output }}\"
  outer: \"{{ steps.plan.output }}\"
steps:
  - kind: loop
    id: lp
    name: Lp
    steps:
      - { kind: shell_command, id: test, name: Test, command: \"true\" }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: report, name: Report, body: \"{{ steps.test.stderr }}\" }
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

/// A step output read after its step's `on_failure:` goes on with `then: continue` may be missing
/// (BRUK-170): the step may have failed. The handler's own steps read it, which is what they're
/// for, and a loop's attempt goes on past any failure, so neither is warned about; a `then:`
/// directly inside a loop, which does nothing, is.
#[test]
fn reading_a_step_that_may_have_failed_and_then_inside_a_loop_are_warnings() {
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
        - { kind: comment_on_issue, id: tell, name: Tell, body: \"{{ steps.build.stderr }}\" }
      then: continue
  - { kind: comment_on_issue, id: after, name: After, body: \"{{ steps.build.stdout }}\" }
  - kind: loop
    id: fix
    name: Fix
    steps:
      - kind: shell_command
        id: test
        name: Test
        command: cargo test
        on_failure:
          steps:
            - { kind: comment_on_issue, id: note, name: Note, body: \"{{ steps.test.stderr }}\" }
          then: fail
      - { kind: comment_on_issue, id: next, name: Next, body: \"{{ steps.test.stderr }}\" }
",
        &[],
    );
    assert_eq!(
        graph.problems(),
        [
            GraphProblem::ThenInLoop {
                step: "test".to_owned(),
                name: "Test".to_owned(),
            },
            GraphProblem::Output(StepOutputProblem::MayHaveFailed {
                reader: "step 'After'".to_owned(),
                expression: "steps.build.stdout".to_owned(),
                step: "Build".to_owned(),
            }),
        ]
    );
    assert_eq!(
        messages(&graph),
        [
            "step 'Test': `then:` has no effect directly inside a loop; the loop judges the attempt",
            "step 'After' reads '{{ steps.build.stdout }}' where it may be missing: step 'Build' may have failed, and its `on_failure:` goes on with `then: continue`",
        ]
    );
    assert!(
        graph
            .problems()
            .iter()
            .all(|problem| problem.severity() == DiagnosticSeverity::Warning)
    );
    assert_eq!(graph.refusal(), None);
    // Directly in the loop, the handler goes on in the attempt whatever it says.
    let test = graph.node_at(&"fix/test".parse().unwrap()).unwrap();
    let handler = graph.handler_of(Handles::Node(test)).unwrap();
    assert!(matches!(
        graph.region(handler).kind,
        RegionKind::Handler {
            then: HandlerThen::Continue,
            ..
        }
    ));
}

#[test]
fn a_module_steps_outputs_are_checked_against_what_its_type_declares() {
    let graph = compile(
        "id: wf
name: Wf
steps:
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

/// An approval gate gives the person's `choice` beside what every step gives (BRUK-171), whether
/// it offers its own choices or Approve and Request Changes; no other step gives one.
#[test]
fn an_approval_gate_gives_the_choice_its_person_made() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: approval_gate
    id: decide
    name: Decide
    choices: [{ id: agent, label: Send to an agent }]
  - { kind: approval_gate, id: review, name: Review }
  - { kind: shell_command, id: build, name: Build, command: make }
  - kind: comment_on_issue
    id: note
    name: Note
    body: \"{{ steps.decide.choice }} {{ steps.decide.output }} {{ steps.review.choice }} {{ steps.build.choice }}\"
",
        &[],
    );
    assert_eq!(
        messages(&graph),
        [
            "step 'Note' reads '{{ steps.build.choice }}', which step 'Build' doesn't give: it gives output, stdout, stderr and exit_code"
        ]
    );
}

/// The diagram's items, each as one line: a step by its path, a block as `[kind path: …]` with
/// its rows and a loop's `passes when` (and `stops when`, with one), a parallel block with its
/// `on_merge_conflict:`, and each with its `on_failure:`.
fn draw(items: &[DiagramItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            DiagramItem::Step(step) => match &step.on_failure {
                Some(handler) => format!(
                    "{} (on failure {} then {:?})",
                    step.path,
                    draw(&handler.steps).join(", "),
                    handler.then
                ),
                None => step.path.to_string(),
            },
            DiagramItem::Block(block) => {
                let rows: Vec<String> = block.rows.iter().map(|row| draw(row).join(", ")).collect();
                let mut drawn = match &block.kind {
                    BlockKind::Loop {
                        max_attempts,
                        passes_when,
                        stops_when,
                        ..
                    } => format!(
                        "[loop {} max {max_attempts}, passes when {}{}: {}",
                        block.path,
                        passes_when.as_deref().unwrap_or("-"),
                        stops_when
                            .as_deref()
                            .map(|stops| format!(", stops when {stops}"))
                            .unwrap_or_default(),
                        rows.join(" | ")
                    ),
                    BlockKind::Composite { uses } => {
                        format!(
                            "[composite {} uses {uses}: {}",
                            block.path,
                            rows.join(" | ")
                        )
                    }
                    BlockKind::Branch { cases } => format!(
                        "[branch {}: {}",
                        block.path,
                        cases
                            .iter()
                            .zip(&rows)
                            .map(|(case, row)| format!("{} when {}: {row}", case.id, case.when))
                            .collect::<Vec<_>>()
                            .join(" | ")
                    ),
                    BlockKind::Parallel { lanes, .. } => format!(
                        "[parallel {} when {}: {}",
                        block.path,
                        block.kind.joins_when().unwrap_or_default(),
                        lanes
                            .iter()
                            .zip(&rows)
                            .map(|(lane, row)| format!("{}: {row}", lane.id))
                            .collect::<Vec<_>>()
                            .join(" || ")
                    ),
                };
                if !block.pick.is_empty() {
                    drawn.push_str(&format!("; pick {}", draw(&block.pick).join(", ")));
                }
                if !block.on_merge_conflict.is_empty() {
                    drawn.push_str(&format!(
                        "; on merge conflict {}",
                        draw(&block.on_merge_conflict).join(", ")
                    ));
                }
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

/// The fix-issue workflow's diagram, from its graph (BRUK-168): its composite and the loops, one
/// in it and the review loop after it (BRUK-172), as blocks with their steps inside, each loop's
/// `on_failure:` as what runs once it runs out of attempts, each step with its title, kind and who
/// runs it.
#[test]
fn the_fix_issue_workflow_draws_its_composite_and_loops_as_blocks() {
    let catalog = BrukCatalog::builtin_only();
    let workflow = catalog.resolve_workflow("fix-issue").unwrap();
    let diagram = WorkflowGraph::compile(workflow, &catalog).diagram();

    assert_eq!(
        draw(&diagram.items),
        [
            "read_plan",
            "[composite fix_loop uses fix-until-tests-pass: [loop fix_loop/fix_loop max 5, passes \
             when steps.run_tests.exit_code = 0, stops when steps.run_tests.exit_code = 127 || \
             steps.run_tests.exit_code = 126: fix_loop/fix_loop/implement, \
             fix_loop/fix_loop/run_tests; on failure fix_loop/report_failure then Fail]]",
            "[loop review_loop max 3, passes when steps.review_gate.choice = approve: \
             review_loop/polish, review_loop/review_gate; on failure report_review then Fail]",
            "open_pr",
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
    let DiagramItem::Block(review_loop) = &diagram.items[2] else {
        panic!("a block");
    };
    assert_eq!(review_loop.title, "Review until approved");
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

/// A loop's block says when an attempt passes, and its `on_failure:` what happens once it runs
/// out of attempts: its steps and then the run fails, the run going on at once, or nothing for a
/// loop that fails the run or never runs out (BRUK-168, BRUK-170).
#[test]
fn a_loops_block_says_when_an_attempt_passes_and_what_happens_once_it_runs_out() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: rescue
    name: Rescue
    max_attempts: 2
    exit_conditions:
      - { step: test, field: exit_code, operator: equals, expected: \"0\" }
      - { step: test, field: stdout, operator: contains, expected: ok }
    steps:
      - { kind: shell_command, id: test, name: Test, command: cargo test }
    on_failure:
      steps:
        - { kind: comment_on_issue, id: report, name: Report, body: Ran out }
  - kind: loop
    id: go_on
    name: Go on
    steps:
      - { kind: shell_command, id: try_it, name: Try it, command: \"true\" }
    on_failure: { then: continue }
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
    steps:
      - { kind: shell_command, id: again, name: Again, command: \"true\" }
",
        &[],
    );
    assert_eq!(
        draw(&graph.diagram().items),
        [
            "[loop rescue max 2, passes when steps.test.exit_code = 0 && steps.test.stdout ~ ok: \
             rescue/test; on failure report then Fail]",
            "[loop go_on max 3, passes when its last step succeeds: go_on/try_it; on failure  then \
             Continue]",
            "[loop give_up max 3, passes when its last step succeeds: give_up/once]",
            "[loop thrice max 3, passes when -: thrice/again]",
        ]
    );
}

/// A loop's stop conditions read only its own steps, as its exit conditions do (BRUK-226): one on
/// a step outside it reads nothing.
#[test]
fn a_stop_condition_on_a_step_outside_its_loop_reads_nothing() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - { kind: shell_command, id: setup, name: Setup, command: \"true\" }
  - kind: loop
    id: fix
    name: Fix
    stop_conditions:
      any:
        - { step: test, field: exit_code, operator: equals, expected: \"127\" }
        - { step: setup, field: exit_code, operator: equals, expected: \"1\" }
    steps:
      - { kind: shell_command, id: test, name: Test, command: cargo test }
",
        &[],
    );
    assert_eq!(
        messages(&graph),
        [
            "loop 'Fix' has a condition on 'setup', which isn't one of its steps, so it reads nothing"
        ]
    );
}

/// A loop's block says when a failed attempt stops it at once (BRUK-226): its stop conditions
/// joined with `||` under `any`, with `&&` as a list; nothing without them.
#[test]
fn a_loops_block_says_when_a_failed_attempt_stops_it() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    exit_conditions:
      - { step: test, field: exit_code, operator: equals, expected: \"0\" }
    stop_conditions:
      any:
        - { step: test, field: exit_code, operator: equals, expected: \"127\" }
        - { step: test, field: exit_code, operator: equals, expected: \"126\" }
    steps:
      - { kind: shell_command, id: test, name: Test, command: cargo test }
  - kind: loop
    id: thrice
    name: Thrice
    repeat: fixed_count
    max_attempts: 3
    stop_conditions:
      - { step: again, field: exit_code, operator: equals, expected: \"127\" }
      - { step: again, field: stderr, operator: contains, expected: fatal }
    steps:
      - { kind: shell_command, id: again, name: Again, command: \"true\" }
",
        &[],
    );
    assert_eq!(
        draw(&graph.diagram().items),
        [
            "[loop fix max 3, passes when steps.test.exit_code = 0, stops when \
             steps.test.exit_code = 127 || steps.test.exit_code = 126: fix/test]",
            "[loop thrice max 3, passes when -, stops when steps.again.exit_code = 127 && \
             steps.again.stderr ~ fatal: thrice/again]",
        ]
    );
}

/// A step's or block's `on_failure:` draws with it, under it (BRUK-170), saying how the run goes
/// on once it's done: directly in a loop, the attempt goes on, whatever its `then:` says. A
/// `fail` step draws as one.
#[test]
fn steps_and_blocks_draw_their_handlers_with_them() {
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
        - { kind: comment_on_issue, id: tell, name: Tell, body: Broke }
      then: continue
  - kind: composite
    id: review
    name: Review
    uses: pair
    on_failure:
      steps:
        - { kind: fail, id: stop, name: Stop, message: Review failed }
  - kind: loop
    id: fix
    name: Fix
    steps:
      - kind: shell_command
        id: test
        name: Test
        command: cargo test
        on_failure:
          steps:
            - { kind: shell_command, id: tidy, name: Tidy, command: \"true\" }
          then: fail
",
        &[(
            "pair",
            "id: pair\nname: Pair\nsteps:\n  - { kind: agent_task, id: look, name: Look }\n",
        )],
    );
    let diagram = graph.diagram();
    assert_eq!(
        draw(&diagram.items),
        [
            "build (on failure tell then Continue)",
            "[composite review uses pair: review/look; on failure stop then Fail]",
            "[loop fix max 3, passes when its last step succeeds: fix/test (on failure fix/tidy then \
             Continue)]",
        ]
    );
    let DiagramItem::Block(review) = &diagram.items[1] else {
        panic!("a block");
    };
    let Some(DiagramItem::Step(stop)) = review.on_failure.as_ref().map(|h| &h.steps[0]) else {
        panic!("a step");
    };
    assert_eq!(stop.title, "Stop");
    assert_eq!(stop.step_kind, "fail");
    assert_eq!(stop.actor_badge, "Fail");
    assert_eq!(
        messages(&graph),
        ["step 'Test': `then:` has no effect directly inside a loop; the loop judges the attempt"]
    );
    // It reads back as it was saved, handlers and all.
    let saved = serde_json::to_string(&diagram).unwrap();
    assert_eq!(
        serde_json::from_str::<WorkflowDiagram>(&saved).unwrap(),
        diagram
    );
}

/// A loop inside a loop, and a loop inside a composite inside a loop, draw as blocks inside their
/// blocks; a composite the catalog doesn't have, as a step (BRUK-168).
#[test]
fn blocks_draw_inside_the_blocks_they_are_in() {
    let graph = compile(
        "id: wf
name: Wf
steps:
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
steps:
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

/// The workflow the branch tests compile (BRUK-173): a branch on what `size` gave, with a case
/// of two steps, a case of none and an `else:`, and what comes after it.
const BRANCHING: &str = "id: wf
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
          - { step: size, field: status, operator: equals, expected: ok }
        steps:
          - { kind: agent_task, id: split, name: Split }
          - { kind: shell_command, id: merge, name: Merge, command: merge }
      - when:
          any:
            - { step: size, field: exit_code, operator: equals, expected: '2' }
    else:
      - { kind: agent_task, id: note, name: Note }
  - { kind: approval_gate, id: ship, name: Ship }
";

/// A branch compiles into its check, which leads to each case's first step, or past the branch
/// for a case with none, and its `else:`. A run plans the steps after it, but no case's, and the
/// steps of the cases it doesn't take are skipped.
#[test]
fn a_branch_compiles_into_its_check_leading_to_each_case() {
    let graph = compile(BRANCHING, &[]);
    assert_eq!(graph.problems(), []);
    assert_eq!(
        edges(&graph),
        [
            "size -Next-> route",
            "size -Failure-> end:failed",
            "route -Case(0)-> route/split",
            "route -Else-> route/note",
            "route -Case(1)-> ship",
            "route/split -Next-> route/merge",
            "route/split -Failure-> end:failed",
            "route/merge -Next-> ship",
            "route/merge -Failure-> end:failed",
            "route/note -Next-> ship",
            "route/note -Failure-> end:failed",
            "ship -Approve-> end:ok",
            "ship -Failure-> end:failed",
        ]
    );
    assert_eq!(planned(&graph), ["size", "ship"]);
    let at = |path: &str| graph.node_at(&path.parse().unwrap()).unwrap();
    let from = |path: &str| paths(&graph, graph.walk_from(at(path)));
    assert_eq!(from("size"), ["size", "route", "ship"]);
    assert_eq!(from("route/split"), ["route/split", "route/merge", "ship"]);
    assert_eq!(from("route/note"), ["route/note", "ship"]);

    let NodeKind::BranchCheck(branch) = graph.node(at("route")).kind else {
        panic!("a branch's check");
    };
    assert_eq!(graph.region(branch).path.to_string(), "route");
    assert_eq!(
        paths(&graph, graph.skipped_steps(branch, Some(0))),
        ["route/note"]
    );
    assert_eq!(
        paths(&graph, graph.skipped_steps(branch, Some(1))),
        ["route/split", "route/merge", "route/note"]
    );
    assert_eq!(
        paths(&graph, graph.skipped_steps(branch, None)),
        ["route/split", "route/merge"]
    );
    // Not in a loop, a case's steps are no attempt's.
    assert_eq!(graph.attempt_loop(at("route/split")), None);
}

/// Directly in a loop, a branch's steps are the attempt's, as the loop's own are, and its exit
/// conditions may read them.
#[test]
fn a_branchs_steps_directly_in_a_loop_are_its_attempts() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    exit_conditions:
      - { step: retest, field: status, operator: equals, expected: ok }
    steps:
      - { kind: shell_command, id: test, name: Test, command: make test }
      - kind: branch
        id: route
        name: Route
        cases:
          - when:
              - { step: test, field: status, operator: equals, expected: failed }
            steps:
              - { kind: shell_command, id: retest, name: Retest, command: make test }
",
        &[],
    );
    assert_eq!(graph.problems(), []);
    let at = |path: &str| graph.node_at(&path.parse().unwrap()).unwrap();
    let fix = graph.node(at("fix/test")).region;
    assert_eq!(graph.attempt_loop(at("fix/route/retest")), fix);
    assert_eq!(
        graph.attempt_loop_around(graph.node(at("fix/route/retest")).region),
        fix
    );
}

/// Reading a step of a case after its branch is a warning: the run may have taken another case.
/// A step of the case itself reads it as usual, and the branch gives which case it took. A
/// branch's conditions read the steps before it as `{{ steps.<step>.<field> }}` does, a step's
/// status among them.
#[test]
fn reading_a_step_a_branch_may_have_skipped_is_a_warning() {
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
          - { step: size, field: status, operator: equals, expected: ok }
          - { step: size, field: choice, operator: equals, expected: big }
          - { step: later, field: stdout, operator: equals, expected: x }
        steps:
          - { kind: shell_command, id: split, name: Split, command: split }
          - { kind: comment_on_issue, id: tell, name: Tell, body: \"{{ steps.split.stdout }}\" }
  - kind: comment_on_issue
    id: after
    name: After
    body: \"{{ steps.route.case }} {{ steps.split.stdout }}\"
  - { kind: shell_command, id: later, name: Later, command: 'true' }
",
        &[],
    );
    assert_eq!(
        messages(&graph),
        [
            // A condition may read a step's status, as a loop's exit condition may.
            "branch 'Route' reads '{{ steps.size.choice }}', which step 'Size' doesn't give: it gives output, stdout, stderr, exit_code and status",
            "branch 'Route' reads '{{ steps.later.stdout }}' where it may be missing: step 'Later' doesn't always run before it",
            "step 'After' reads '{{ steps.split.stdout }}' where it may be missing: step 'Split' is skipped when branch 'Route' takes another case",
        ]
    );
    assert_eq!(graph.refusal(), None);
}

/// A loop's exit condition may read any output its step gives by its name (BRUK-173), and
/// Validate warns about one its step doesn't give, as for a misspelt field.
#[test]
fn a_loops_exit_condition_on_an_output_its_step_doesnt_give_is_a_warning() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: poll
    name: Poll
    exit_conditions:
      - { step: check, field: stdot, operator: contains, expected: ready }
      - { step: post, field: message_id, operator: not_equals, expected: '' }
    steps:
      - { kind: shell_command, id: check, name: Check, command: curl }
      - { kind: module_step, id: post, name: Post, uses: acme.chat/post }
",
        &[],
    );
    assert_eq!(
        messages(&graph),
        [
            "loop 'Poll' reads '{{ steps.check.stdot }}', which step 'Check' doesn't give: it gives output, stdout, stderr and exit_code"
        ]
    );
    assert_eq!(graph.refusal(), None);
}

/// A branch draws as a block with a row for each case, saying when the branch takes it, and one
/// for its `else:`.
#[test]
fn a_branch_draws_its_cases_as_rows() {
    let graph = compile(BRANCHING, &[]);
    assert_eq!(
        draw(&graph.diagram().items),
        [
            "size",
            "[branch route: big when steps.size.stdout ~ big && steps.size.status = ok: route/split, route/merge | case-2 when steps.size.exit_code = 2:  | else when otherwise: route/note]",
            "ship",
        ]
    );
}

/// The workflow the parallel block tests compile (BRUK-175): a block of three lanes, one of two
/// steps, one of an agent step and one of none, between two steps.
const PARALLEL: &str = "id: wf
name: Wf
steps:
  - { kind: shell_command, id: plan, name: Plan, command: plan }
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: lint
        steps:
          - { kind: shell_command, id: lint, name: Lint, command: lint, writes: false }
          - { kind: shell_command, id: fmt, name: Fmt, command: fmt, writes: false }
      - id: review
        steps:
          - { kind: agent_task, id: review, name: Review }
      - id: idle
        steps: []
  - { kind: shell_command, id: ship, name: Ship, command: ship }
";

/// A parallel block compiles into its fork, which leads to each lane's first step, each lane's
/// steps in a region at `<block>/<lane>`, and its join, which each lane ends at, done or failed. A
/// run plans every lane's steps, and the steps after the block.
#[test]
fn a_parallel_block_compiles_into_its_fork_its_lanes_and_its_join() {
    let graph = compile(PARALLEL, &[]);
    assert_eq!(graph.problems(), []);
    assert_eq!(
        edges(&graph),
        [
            "plan -Next-> checks",
            "plan -Failure-> end:failed",
            "checks -Fork(0)-> checks/lint/lint",
            "checks -Fork(1)-> checks/review/review",
            "checks -Fork(2)-> checks:lane-done",
            "checks/lint/lint -Next-> checks/lint/fmt",
            "checks/lint/lint -Failure-> checks:lane-failed",
            "checks/lint/fmt -Next-> checks:lane-done",
            "checks/lint/fmt -Failure-> checks:lane-failed",
            "checks/review/review -Next-> checks:lane-done",
            "checks/review/review -Failure-> checks:lane-failed",
            "checks -Next-> ship",
            "checks -Failure-> end:failed",
            "ship -Next-> end:ok",
            "ship -Failure-> end:failed",
        ]
    );
    assert_eq!(
        planned(&graph),
        [
            "plan",
            "checks/lint/lint",
            "checks/lint/fmt",
            "checks/review/review",
            "ship"
        ]
    );
    let at = |path: &str| graph.node_at(&path.parse().unwrap()).unwrap();
    let from = |path: &str| paths(&graph, graph.walk_from(at(path)));
    assert_eq!(
        from("checks/lint/fmt"),
        ["checks/lint/fmt", "checks", "ship"]
    );
    let NodeKind::Fork(block) = graph.node(at("checks")).kind else {
        panic!("a parallel block's fork is at its path");
    };
    let (fork, join) = graph.fork_and_join(block).unwrap();
    assert_eq!(fork, at("checks"));
    assert!(matches!(graph.node(join).kind, NodeKind::Join(of) if of == block));
    let lane = graph.lane_region(block, 1).unwrap();
    assert_eq!(graph.region(lane).path.to_string(), "checks/review");
    assert_eq!(graph.lane_of(at("checks/review/review"), block), Some(1));
    assert_eq!(graph.lane_of(at("ship"), block), None);
    assert_eq!(
        paths(&graph, graph.lane_steps().map(|(id, _)| id)),
        [
            "checks/lint/lint",
            "checks/lint/fmt",
            "checks/review/review"
        ]
    );
}

/// Under `join: all`, a block goes on only once every lane can end done: one that always fails
/// keeps the steps after it from running. Under `join: first`, one lane is enough.
#[test]
fn a_join_goes_on_as_its_block_says_it_is_done() {
    let workflow = |join: &str| {
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: race
    name: Race
    join: {join}
    lanes:
      - id: quick
        steps:
          - {{ kind: fail, id: give_up, name: Give up, message: Too slow }}
      - id: slow
        steps:
          - {{ kind: agent_task, id: think, name: Think }}
  - {{ kind: agent_task, id: after, name: After }}
"
        )
    };
    assert_eq!(
        messages(&compile(&workflow("all"), &[])),
        ["step 'After' never runs: nothing in the workflow leads to it"]
    );
    assert_eq!(
        messages(&compile(&workflow("first"), &[])),
        Vec::<String>::new()
    );
}

/// A step in a lane can't read a step of another lane of its block, which runs beside it: that
/// keeps the workflow from running. After a block under `join: all` every lane's steps have run;
/// under `join: first`, Bruk may have stopped the lane before its step ran, which is a warning.
/// The block gives its `status`, its `lanes`, its `conflicts` and `conflicts.files` (BRUK-177),
/// and each lane's fields.
#[test]
fn lanes_dont_read_each_other_and_a_first_block_may_have_stopped_a_lane() {
    let workflow = |join: &str| {
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    join: {join}
    lanes:
      - id: lint
        steps:
          - {{ kind: shell_command, id: lint, name: Lint, command: lint, writes: false }}
      - id: review
        steps:
          - {{ kind: agent_task, id: review, name: Review, prompt: 'Lint said {{{{ steps.lint.stdout }}}}' }}
  - kind: agent_task
    id: after
    name: After
    prompt: '{{{{ steps.review.output }}}} {{{{ steps.checks.status }}}} {{{{ steps.checks.lanes }}}} {{{{ steps.checks.lanes.lint.status }}}} {{{{ steps.checks.lanes.nope.status }}}}'
"
        )
    };
    let all = compile(&workflow("all"), &[]);
    assert_eq!(
        messages(&all),
        [
            "step 'Review' reads '{{ steps.lint.stdout }}', but step 'Lint' is in another lane of parallel block 'Checks': lanes run at once and don't read each other",
            "step 'After' reads '{{ steps.checks.lanes.nope.status }}', which step 'Checks' doesn't give: it gives status, lanes, conflicts, conflicts.files, lanes.lint.status, lanes.lint.output, lanes.lint.changes, lanes.lint.diff, lanes.review.status, lanes.review.output, lanes.review.changes and lanes.review.diff",
        ]
    );
    assert!(all.refusal().is_some_and(|problem| matches!(
        problem,
        GraphProblem::Output(StepOutputProblem::OtherLane { .. })
    )));
    let first = compile(&workflow("first"), &[]);
    assert!(messages(&first).contains(
        &"step 'After' reads '{{ steps.review.output }}' where it may be missing: step 'Review' is in a lane of parallel block 'Checks', which stops its other lanes once one succeeds".to_owned()
    ));
}

/// A lane may change the run's files (BRUK-176): it works in a copy of them. A step that opens a
/// pull request still can't be in a lane. The lanes that write are those with a shell command that
/// doesn't say `writes: false`, or an agent step whose agent's sandbox writes, once its host says
/// the project's does; under `join: all`, more than one of them can conflict, which Validate
/// notes.
#[test]
fn lanes_may_write_but_not_open_a_pull_request() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: work
    name: Work
    lanes:
      - id: build
        steps:
          - { kind: shell_command, id: build, name: Build, command: make }
      - id: ship
        steps:
          - { kind: open_pull_request, id: pr, name: Open PR, title: Ship }
      - id: think
        steps:
          - { kind: agent_task, id: think, name: Think }
",
        &[],
    );
    assert_eq!(
        messages(&graph),
        [
            "step 'Open PR' opens a pull request inside parallel block 'Work': open it after the block, once its lanes are done",
        ]
    );
    assert!(graph.refusal().is_some());
    let catalog = BrukCatalog::builtin_only();
    let block = graph
        .regions()
        .iter()
        .position(|region| matches!(region.kind, RegionKind::Parallel { .. }))
        .map(RegionId)
        .unwrap();
    let writers = graph.writing_lanes(|step| {
        lane_writer(
            step,
            &catalog,
            Some(factory_types::ProjectSandboxMode::WorkspaceWrite),
            &|_| None,
        )
    });
    assert_eq!(writers, [(block, 0), (block, 2)].into());
    let read_only = graph.writing_lanes(|step| {
        lane_writer(
            step,
            &catalog,
            Some(factory_types::ProjectSandboxMode::ReadOnly),
            &|_| None,
        )
    });
    assert_eq!(read_only, [(block, 0)].into());
}

/// Under `join: all`, a block with more than one lane that writes can conflict, and Validate notes
/// that a conflict will wait for a person; a nested block's writing lane makes the lane it is in
/// one that writes. Under `join: first`, only one lane's changes are kept, so nothing conflicts.
#[test]
fn a_block_whose_lanes_may_conflict_is_noted() {
    let workflow = |join: &str| {
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: work
    name: Work
    join: {join}
    lanes:
      - id: build
        steps:
          - {{ kind: shell_command, id: build, name: Build, command: make }}
      - id: nested
        steps:
          - kind: parallel
            id: inner
            name: Inner
            lanes:
              - id: docs
                steps:
                  - {{ kind: shell_command, id: docs, name: Docs, command: make docs }}
              - id: lint
                steps:
                  - {{ kind: shell_command, id: lint, name: Lint, command: lint, writes: false }}
"
        )
    };
    let all = compile(&workflow("all"), &[]);
    assert_eq!(
        messages(&all),
        [
            "parallel block 'Work' has more than one lane that changes files. Conflicts here will wait for you."
        ]
    );
    assert!(all.refusal().is_none());
    let first = compile(&workflow("first"), &[]);
    assert!(messages(&first).is_empty(), "{:?}", messages(&first));
}

/// A parallel block with `on_merge_conflict:` steps (BRUK-177), its lanes `one` and `two` both
/// changing files, under `join`.
fn resolving_block(join: &str) -> String {
    format!(
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    join: {join}
    lanes:
      - id: one
        steps:
          - {{ kind: shell_command, id: one, name: One, command: one }}
      - id: two
        steps:
          - {{ kind: shell_command, id: two, name: Two, command: two }}
    on_merge_conflict:
      - kind: approval_gate
        id: resolve
        name: Resolve
        prompt: 'Resolve {{{{ steps.checks.conflicts }}}} ({{{{ steps.checks.conflicts.files }}}}, {{{{ steps.checks.status }}}}, {{{{ steps.one.output }}}})'
      - {{ kind: shell_command, id: tidy, name: Tidy, command: tidy }}
    on_failure:
      steps:
        - {{ kind: shell_command, id: report, name: Report, command: report }}
  - {{ kind: agent_task, id: ship, name: Ship, prompt: 'Ship {{{{ steps.checks.conflicts }}}}' }}
"
    )
}

/// A parallel block's `on_merge_conflict:` steps (BRUK-177) are a region of their own in the block,
/// off the straight way through: under `join: all` its join leads to the first of them, and the
/// last leads back to it; a failure of one of them is the block's, which its `on_failure:` takes.
/// They read what the block gives, `conflicts` and `conflicts.files` among it, as the steps after
/// it do; and the block's writing lanes aren't noted as a conflict waiting for a person, as the
/// steps take it. The diagram draws them in the block, under its lanes.
#[test]
fn on_merge_conflict_steps_follow_the_join_and_lead_back_to_it() {
    let graph = compile(&resolving_block("all"), &[]);
    assert_eq!(messages(&graph), Vec::<String>::new());
    let drawn = edges(&graph);
    for edge in [
        "checks -MergeConflict-> checks/resolve",
        "checks/resolve -Approve-> checks/tidy",
        "checks/tidy -Next-> checks",
        "checks/resolve -Failure-> report",
        "checks/tidy -Failure-> report",
        "checks -Next-> ship",
    ] {
        assert!(drawn.contains(&edge.to_owned()), "{edge}: {drawn:#?}");
    }
    let resolve = graph.node_at(&"checks/resolve".parse().unwrap()).unwrap();
    let region = graph.node(resolve).region.unwrap();
    assert_eq!(graph.region(region).kind, RegionKind::ConflictHandler);
    assert_eq!(graph.region(region).path.to_string(), "checks");
    let block = graph.region(region).parent.unwrap();
    assert!(matches!(
        graph.region(block).kind,
        RegionKind::Parallel { .. }
    ));
    assert_eq!(graph.conflict_handler_of(block), Some(region));
    assert!(!planned(&graph).contains(&"checks/resolve".to_owned()));
    assert_eq!(
        draw(&graph.diagram().items),
        [
            "[parallel checks when all lanes: one: checks/one/one || two: checks/two/two; on merge conflict checks/resolve, checks/tidy; on failure report then Fail]",
            "ship",
        ]
    );
}

/// Under `join: first` only one lane's changes come in, so nothing conflicts: a block's
/// `on_merge_conflict:` steps never run, which is a warning, and the only one about them.
#[test]
fn on_merge_conflict_under_first_is_a_warning() {
    let graph = compile(&resolving_block("first"), &[]);
    assert_eq!(
        messages(&graph),
        [
            "parallel block 'Checks' has `on_merge_conflict:` steps, which never run: with `join: first` only one lane's changes come in, so nothing conflicts"
        ]
    );
    assert_eq!(graph.problems()[0].severity(), DiagnosticSeverity::Warning);
    assert!(graph.refusal().is_none());
    assert!(
        !edges(&graph)
            .iter()
            .any(|edge| edge.contains("MergeConflict"))
    );
}

/// A parallel block whose lanes `one` and `two` both change files (BRUK-178), under `join`, with
/// `pick` as its `pick:` steps, as the workflow file has them, and `after` the step after it.
fn picking_block(join: &str, pick: &str, after: &str) -> String {
    format!(
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: attempts
    name: Attempts
    join: {join}
    lanes:
      - id: one
        steps:
          - {{ kind: shell_command, id: one, name: One, command: one }}
      - id: two
        steps:
          - {{ kind: shell_command, id: two, name: Two, command: two }}
{pick}    on_failure:
      steps:
        - {{ kind: shell_command, id: report, name: Report, command: report }}
  - {{ kind: agent_task, id: ship, name: Ship, prompt: '{after}' }}
"
    )
}

/// `pick:` steps that read what the block gives, and end with a gate offering its lanes.
const PICK_STEPS: &str = "    pick:
      - kind: agent_task
        id: judge
        name: Judge
        prompt: 'Which of {{ steps.attempts.lanes }} is better? {{ steps.attempts.lanes.one.diff }} {{ steps.attempts.lanes.two.status }}'
      - { kind: approval_gate, id: choose, name: Choose, choices: lanes }
";

/// A `join: pick` block's `pick:` steps (BRUK-178) are a region of their own in the block, on the
/// straight way through: its join leads to the first of them once its lanes are done, and the last
/// leads back to it, from where the run goes on after the block; a failure of one of them is the
/// block's, which its `on_failure:` takes. They read what the block gives, as the steps after it
/// do, `picked` among it; and the block's writing lanes aren't noted as conflicting, as only one
/// lane's changes come in. The diagram draws them in the block, under its lanes.
#[test]
fn pick_steps_follow_the_join_and_lead_back_to_it() {
    let graph = compile(
        &picking_block("pick", PICK_STEPS, "Ship {{ steps.attempts.picked }}"),
        &[],
    );
    assert_eq!(messages(&graph), Vec::<String>::new());
    let drawn = edges(&graph);
    for edge in [
        "attempts -Pick-> attempts/judge",
        "attempts/judge -Next-> attempts/choose",
        "attempts/choose -Approve-> attempts",
        "attempts/judge -Failure-> report",
        "attempts/choose -Failure-> report",
        "attempts -Next-> ship",
        "attempts -Failure-> report",
    ] {
        assert!(drawn.contains(&edge.to_owned()), "{edge}: {drawn:#?}");
    }
    let judge = graph.node_at(&"attempts/judge".parse().unwrap()).unwrap();
    let region = graph.node(judge).region.unwrap();
    assert_eq!(graph.region(region).kind, RegionKind::PickHandler);
    assert_eq!(graph.region(region).path.to_string(), "attempts");
    let block = graph.region(region).parent.unwrap();
    assert!(matches!(
        graph.region(block).kind,
        RegionKind::Parallel { .. }
    ));
    assert_eq!(graph.pick_handler_of(block), Some(region));
    assert_eq!(graph.conflict_handler_of(block), None);
    // A run going straight through runs them: a pick always happens.
    let planned = planned(&graph);
    for step in ["attempts/judge", "attempts/choose", "ship"] {
        assert!(planned.contains(&step.to_owned()), "{step}: {planned:?}");
    }
    assert_eq!(
        draw(&graph.diagram().items),
        [
            "[parallel attempts when the lane it picks: one: attempts/one/one || two: attempts/two/two; pick attempts/judge, attempts/choose; on failure report then Fail]",
            "ship",
        ]
    );
}

/// What keeps a `join: pick` block from running (BRUK-178): no `pick:` steps, or ones that end
/// with a step that can't name a lane, and a gate offering `choices: lanes` outside them. Under
/// another `join` its `pick:` steps never run, which is a warning, and the only one about them;
/// nor does the block give `picked` there.
#[test]
fn pick_steps_that_cant_pick_are_refused() {
    let without = compile(&picking_block("pick", "", "Ship"), &[]);
    assert_eq!(
        messages(&without),
        [
            "parallel block 'Attempts' has `join: pick` but no `pick:` steps to choose the lane it keeps"
        ]
    );
    assert!(matches!(
        without.refusal(),
        Some(GraphProblem::PickWithoutSteps { .. })
    ));

    let unnamed = "    pick:\n      - { kind: approval_gate, id: choose, name: Choose }\n";
    let unnamed = compile(&picking_block("pick", unnamed, "Ship"), &[]);
    assert_eq!(
        messages(&unnamed),
        [
            "parallel block 'Attempts' ends its `pick:` steps with 'Choose', which can't name a lane: end them with an approval gate with `choices: lanes`, or an agent or shell step whose output is a lane's id"
        ]
    );
    assert!(matches!(
        unnamed.refusal(),
        Some(GraphProblem::PickNamesNoLane { .. })
    ));

    let outside = compile(
        "id: wf\nname: Wf\nsteps:\n  - { kind: approval_gate, id: decide, name: Decide, choices: lanes }\n",
        &[],
    );
    assert_eq!(
        messages(&outside),
        [
            "approval gate 'Decide' offers `choices: lanes`, which only a parallel block's `pick:` steps have to offer: give it choices of its own"
        ]
    );
    assert!(outside.refusal().is_some());

    let first = compile(
        &picking_block("first", PICK_STEPS, "Ship {{ steps.attempts.picked }}"),
        &[],
    );
    let said = messages(&first);
    assert!(
        said.contains(&"parallel block 'Attempts' has `pick:` steps, which never run: only `join: pick` runs them, not `join: first`".to_owned()),
        "{said:#?}"
    );
    assert!(
        said.iter().any(|message| message.starts_with(
            "step 'Ship' reads '{{ steps.attempts.picked }}', which step 'Attempts' doesn't give"
        )),
        "{said:#?}"
    );
    assert!(
        !said.iter().any(|message| message.contains("never runs")),
        "{said:#?}"
    );
    assert!(!edges(&first).iter().any(|edge| edge.contains("Pick")));
}

/// After a `join: pick` block, and in its `pick:` steps, what a lane's step gave may be missing
/// (BRUK-178): the block goes on once any lane succeeds, and keeps only the lane it picks. Its
/// `lanes` fields are what to read instead.
#[test]
fn a_pick_block_may_not_keep_a_lane() {
    let pick = "    pick:\n      - { kind: agent_task, id: judge, name: Judge, prompt: 'One said {{ steps.one.output }}' }\n";
    let graph = compile(
        &picking_block("pick", pick, "Ship {{ steps.two.output }}"),
        &[],
    );
    assert_eq!(
        messages(&graph),
        [
            "step 'Judge' reads '{{ steps.one.output }}' where it may be missing: step 'One' is in a lane of parallel block 'Attempts', which goes on once any lane succeeds and keeps only the lane it picks",
            "step 'Ship' reads '{{ steps.two.output }}' where it may be missing: step 'Two' is in a lane of parallel block 'Attempts', which goes on once any lane succeeds and keeps only the lane it picks",
        ]
    );
    assert!(graph.refusal().is_none());
}

/// A parallel block's `pick:` steps (BRUK-178) are read from its file and written back with it,
/// after its lanes; a block without them writes none, and none may have a lane's id.
#[test]
fn a_parallel_blocks_pick_steps_are_read_and_written_back() {
    let yaml = picking_block("pick", PICK_STEPS, "Ship");
    let workflow = WorkflowDef::parse_yaml(
        "wf",
        &yaml,
        crate::definitions::DefinitionOrigin::BuiltIn,
        "wf.yaml",
    )
    .unwrap();
    let crate::definitions::WorkflowNodeDef::Parallel(block) = &workflow.nodes[0] else {
        panic!("a parallel block");
    };
    assert_eq!(block.join, crate::definitions::JoinMode::Pick);
    let ids: Vec<&str> = block.pick.iter().map(|step| step.id()).collect();
    assert_eq!(ids, ["judge", "choose"]);
    assert_eq!(block.pick_output().as_deref(), Some("choose.choice"));
    let written = workflow.to_yaml().unwrap();
    assert_eq!(written.matches("pick:").count(), 1, "{written}");
    assert!(written.contains("join: pick"), "{written}");
    assert!(
        written.find("lanes:").unwrap() < written.find("pick:").unwrap(),
        "{written}"
    );
    let reparsed = WorkflowDef::parse_yaml(
        "wf",
        &written,
        crate::definitions::DefinitionOrigin::BuiltIn,
        "wf.yaml",
    )
    .unwrap();
    assert_eq!(reparsed, workflow);

    let judged = picking_block(
        "pick",
        "    pick:\n      - { kind: agent_task, id: judge, name: Judge }\n",
        "Ship",
    );
    let workflow = WorkflowDef::parse_yaml(
        "wf",
        &judged,
        crate::definitions::DefinitionOrigin::BuiltIn,
        "wf.yaml",
    )
    .unwrap();
    let crate::definitions::WorkflowNodeDef::Parallel(block) = &workflow.nodes[0] else {
        panic!("a parallel block");
    };
    assert_eq!(block.pick_output().as_deref(), Some("judge.output"));

    let same_id = picking_block(
        "pick",
        "    pick:\n      - { kind: agent_task, id: one, name: Judge }\n",
        "Ship",
    );
    assert_eq!(
        WorkflowDef::parse_yaml(
            "wf",
            &same_id,
            crate::definitions::DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .map(|_| ())
        .map_err(|err| err.to_string()),
        Err("parallel block 'attempts' has a `pick:` step with the id 'one', which one of its lanes has too: give the step another".to_owned())
    );
}

/// Directly in a loop, a parallel block is a step of the attempt as a whole: its lanes' steps are
/// the lanes', and the attempt goes on after the block whether it failed or not.
#[test]
fn a_parallel_block_in_a_loop_is_a_step_of_its_attempts() {
    let graph = compile(
        "id: wf
name: Wf
steps:
  - kind: loop
    id: fix
    name: Fix
    max_attempts: 3
    steps:
      - kind: parallel
        id: checks
        name: Checks
        lanes:
          - id: one
            steps:
              - { kind: shell_command, id: test, name: Test, command: test, writes: false }
          - id: two
            steps:
              - { kind: agent_task, id: look, name: Look }
      - { kind: shell_command, id: patch, name: Patch, command: patch }
",
        &[],
    );
    assert_eq!(graph.problems(), []);
    let at = |path: &str| graph.node_at(&path.parse().unwrap()).unwrap();
    assert_eq!(graph.attempt_loop(at("fix/checks/one/test")), None);
    assert!(graph.attempt_loop(at("fix/patch")).is_some());
    let joins: Vec<String> = edges(&graph)
        .into_iter()
        .filter(|edge| {
            edge.starts_with("fix/checks -Next") || edge.starts_with("fix/checks -Failure")
        })
        .collect();
    assert_eq!(
        joins,
        [
            "fix/checks -Next-> fix/patch",
            "fix/checks -Failure-> fix/patch"
        ]
    );
}

/// A parallel block draws as a block with a row for each lane, side by side, saying when it's
/// done.
#[test]
fn a_parallel_block_draws_its_lanes_as_rows() {
    let graph = compile(PARALLEL, &[]);
    assert_eq!(
        draw(&graph.diagram().items),
        [
            "plan",
            "[parallel checks when all lanes: lint: checks/lint/lint, checks/lint/fmt || review: checks/review/review || idle: ]",
            "ship",
        ]
    );
}

/// A parallel block's settings are checked as its file is read: `on_lane_failure` only under
/// `join: all`, lane ids as a branch's case ids are, unique within their block only, and no
/// `on_merge_conflict:` step with a lane's id (BRUK-177), whose path would be the lane's.
#[test]
fn a_parallel_blocks_lanes_and_settings_are_checked_as_its_file_is_read() {
    let parse = |yaml: &str| {
        WorkflowDef::parse_yaml(
            "wf",
            yaml,
            crate::definitions::DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .map(|_| ())
        .map_err(|err| err.to_string())
    };
    let block = |settings: &str, lanes: &[&str]| {
        let lanes: String = lanes
            .iter()
            .map(|id| format!("      - id: {id}\n        steps: []\n"))
            .collect();
        format!(
            "id: wf\nname: Wf\nsteps:\n  - kind: parallel\n    id: block\n    name: Block\n{settings}    lanes:\n{lanes}"
        )
    };
    assert_eq!(parse(&block("", &["a", "b"])), Ok(()));
    assert_eq!(
        parse(&block("    join: all\n    on_lane_failure: wait\n", &["a"])),
        Ok(())
    );
    assert_eq!(
        parse(&block("    join: first\n    on_lane_failure: wait\n", &["a"])),
        Err("parallel block 'block' sets `on_lane_failure`, which only `join: all` has: with `join: first` leave it out".to_owned())
    );
    assert_eq!(
        parse(&block("", &["a", "a"])),
        Err("parallel block 'block' has more than one lane with the id 'a'".to_owned())
    );
    assert_eq!(
        parse(&block("", &["'Has Space'"])),
        Err("parallel block 'block' has a lane whose id 'Has Space' isn't lowercase letters, digits, '-' or '_'".to_owned())
    );
    assert_eq!(
        parse(&block("", &["''"])),
        Err("parallel block 'block' has a lane with no id (lane 1): give each lane one".to_owned())
    );
    assert_eq!(
        parse(&format!("max_parallel_steps: 17\n{}", block("", &["a"]))),
        Err("max_parallel_steps must be a whole number from 1 to 16, not 17".to_owned())
    );
    assert_eq!(
        parse(&format!("max_parallel_steps: 2\n{}", block("", &["a"]))),
        Ok(())
    );
    let resolving = "    on_merge_conflict:\n      - { kind: approval_gate, id: a, name: A }\n";
    assert_eq!(parse(&block(resolving, &["b", "c"])), Ok(()));
    assert_eq!(
        parse(&block(resolving, &["b", "a"])),
        Err("parallel block 'block' has an `on_merge_conflict:` step with the id 'a', which one of its lanes has too: give the step another".to_owned())
    );
}

/// A parallel block's `on_merge_conflict:` steps (BRUK-177) are read from its file and written
/// back with it, after its lanes; a block without them writes none.
#[test]
fn a_parallel_blocks_on_merge_conflict_steps_are_read_and_written_back() {
    let yaml = "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: one
        steps: []
    on_merge_conflict:
      - { kind: approval_gate, id: resolve, name: Resolve, prompt: Resolve them }
  - kind: parallel
    id: other
    name: Other
    lanes:
      - id: two
        steps: []
";
    let workflow = WorkflowDef::parse_yaml(
        "wf",
        yaml,
        crate::definitions::DefinitionOrigin::BuiltIn,
        "wf.yaml",
    )
    .unwrap();
    let crate::definitions::WorkflowNodeDef::Parallel(block) = &workflow.nodes[0] else {
        panic!("a parallel block");
    };
    let ids: Vec<&str> = block
        .on_merge_conflict
        .iter()
        .map(|step| step.id())
        .collect();
    assert_eq!(ids, ["resolve"]);
    let written = workflow.to_yaml().unwrap();
    assert_eq!(
        written.matches("on_merge_conflict:").count(),
        1,
        "{written}"
    );
    assert!(
        written.find("lanes:") < written.find("on_merge_conflict:"),
        "{written}"
    );
    let again = WorkflowDef::parse_yaml(
        "wf",
        &written,
        crate::definitions::DefinitionOrigin::BuiltIn,
        "wf.yaml",
    )
    .unwrap();
    assert_eq!(again.nodes, workflow.nodes);
}

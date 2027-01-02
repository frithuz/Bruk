use super::*;
use crate::{
    BrukCatalog, RunExecutionState, RunStepDetail,
    chart::{Document, diagram::Diagram},
    projection::Projection,
    registry::Registry,
    route::Frame,
};

fn path(p: &str) -> NodePath {
    p.parse().unwrap()
}
fn frame(p: &str, states: &[&str], values: &[(&str, u32)]) -> Frame {
    Frame {
        path: path(p),
        active: states.iter().map(|s| path(s)).collect(),
        counters: values.iter().map(|(k, n)| (k.to_string(), *n)).collect(),
        ..Default::default()
    }
}
fn run(diagram: Diagram, frames: Vec<Frame>, working: &[&str]) -> View {
    let mut view = View {
        chart: Some(diagram),
        execution_state: RunExecutionState::Running,
        ..Default::default()
    };
    view.facts.route.frames = frames;
    for p in working {
        view.steps.push(RunStepDetail {
            node_path: path(p),
            status: Status::Running,
            ..Default::default()
        });
    }
    view
}
fn saved(name: &str) -> Diagram {
    if name.starts_with("builtin/") {
        let catalog = crate::catalog::Catalog::load(
            None,
            &crate::catalog::builtins(),
            &[],
            Registry::default(),
        );
        return Diagram::frozen(&catalog.freeze(name).unwrap(), &catalog.registry).unwrap();
    }
    let catalog = BrukCatalog::load_for_project(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    );
    let frozen = catalog.charts.freeze(name).unwrap();
    Diagram::frozen(&frozen, &catalog.charts.registry).unwrap()
}
fn draw(yaml: &str) -> Diagram {
    let doc = Document::parse(yaml).unwrap();
    Diagram::build(&doc, &Projection::build(&doc, &Registry::default()))
}
fn step<'a>(plan: &'a Upcoming, p: &str) -> &'a Next {
    plan.steps
        .iter()
        .find(|s| s.path == path(p))
        .unwrap_or_else(|| {
            panic!(
                "missing {p} among {:?}",
                plan.steps
                    .iter()
                    .map(|s| s.path.to_string())
                    .collect::<Vec<_>>()
            )
        })
}
#[test]
fn second_try_and_bypasses_come_from_the_active_fix_frame() {
    let mut view = run(
        saved("builtin/fix-issue"),
        vec![
            frame("", &["fix"], &[("round", 0)]),
            frame("fix/fix_loop", &["test"], &[("attempt", 2)]),
        ],
        &["fix/fix_loop/test/run_tests"],
    );
    let plan = Upcoming::from_view(&view);
    let retry = plan.loops.iter().find(|r| r.limit == Some(5)).unwrap();
    assert_eq!(retry.remaining, Some(3));
    assert!(!step(&plan, "fix/fix_loop/implement/implement").required);
    assert!(step(&plan, "polish/polish").required);
    assert!(step(&plan, "review/review_gate").required);
    assert_eq!(plan.actions[0].path, path("review/review_gate"));
    assert!(plan.choices.iter().any(|c| c.exits == [126, 127]
        && c.to == path("fix/fix_loop/report")
        && c.condition.contains("skipped")));
    for (value, remaining) in [(Some(0), Some(5)), (Some(5), Some(0)), (None, None)] {
        let counters = &mut view.facts.route.frames[1].counters;
        counters.clear();
        if let Some(n) = value {
            counters.insert("attempt".into(), n);
        }
        let plan = Upcoming::from_view(&view);
        assert_eq!(
            plan.loops
                .iter()
                .find(|r| r.limit == Some(5))
                .unwrap()
                .remaining,
            remaining
        );
        assert_eq!(
            plan.steps
                .iter()
                .any(|s| s.path == path("fix/fix_loop/implement/implement")),
            value != Some(5)
        );
    }
    view.execution_state = RunExecutionState::Paused;
    assert!(!Upcoming::from_view(&view).steps.is_empty());
    view.execution_state = RunExecutionState::Succeeded;
    assert_eq!(Upcoming::from_view(&view), Upcoming::default());
}

#[test]
fn both_successful_branches_are_possible_and_the_join_is_required() {
    let diagram = draw(
        r#"
id: choose
initial: check
states:
  check:
    invoke:
      id: check
      src: bruk.shell
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: a
        - target: b
  a:
    invoke: {id: a, src: bruk.agent, onDone: {target: c}}
  b:
    invoke: {id: b, src: bruk.agent, onDone: {target: c}}
  c:
    invoke: {id: c, src: bruk.gate, onDone: {target: done}}
  done: {type: final}
"#,
    );
    let mut view = run(diagram, vec![frame("", &["check"], &[])], &["check/check"]);
    let plan = Upcoming::from_view(&view);
    assert!(!step(&plan, "a/a").required);
    assert!(!step(&plan, "b/b").required);
    assert_eq!(step(&plan, "a/a").conditions, ["It passes"]);
    assert_eq!(step(&plan, "b/b").conditions, ["Otherwise"]);
    assert!(step(&plan, "c/c").required);
    assert_eq!(plan.steps.last().unwrap().path, path("c/c"));
    view.facts.route.frames.clear();
    assert!(Upcoming::from_view(&view).steps.is_empty());
}
#[test]
fn independent_lanes_surface_a_gate_before_the_join() {
    let diagram = draw(
        r#"
id: lanes
initial: both
states:
  both:
    type: parallel
    states:
      one:
        initial: work
        states:
          work:
            invoke: {id: a, src: bruk.agent, onDone: {target: review}}
          review:
            invoke: {id: gate, src: bruk.gate, onDone: {target: end}}
          end: {type: final}
      two:
        initial: work
        states:
          work:
            invoke: {id: b, src: bruk.agent, onDone: {target: end}}
          end: {type: final}
    onDone:
      actions: [{type: bruk.join, params: {field: result, policy: all}}]
      target: after
  after:
    invoke: {id: later, src: bruk.gate, onDone: {target: done}}
  done: {type: final}
"#,
    );
    let mut view = run(
        diagram,
        vec![frame("", &["both", "both/one/work", "both/two/work"], &[])],
        &["both/one/work/a", "both/two/work/b"],
    );
    let plan = Upcoming::from_view(&view);
    assert_eq!(plan.actions[0].path, path("both/one/review/gate"));
    let pending = plan.next_request(&view).unwrap();
    assert_eq!(pending.path, path("both/one/review/gate"));
    assert_eq!(pending.when, "In a parallel lane");
    assert_eq!(
        step(&plan, "both/one/review/gate").lanes,
        [path("both/one")]
    );
    assert_eq!(
        step(&plan, "after/later").after_join.as_deref(),
        Some("After all lanes finish")
    );
    view.facts
        .route
        .requests
        .insert("req".into(), path("both/one/review/gate"));
    let plan = Upcoming::from_view(&view);
    assert!(plan.actions[0].pending);
    assert_eq!(plan.actions.len(), 2);
}

#[test]
fn nested_review_has_distinct_outer_and_validation_limits() {
    let prefix = "mergeability/mergeability";
    let mut view = run(
        saved("project/implement-feature"),
        vec![
            frame("", &["mergeability"], &[("review_round", 2)]),
            frame(
                prefix,
                &[
                    "reviews/correctness/review",
                    "reviews/security_data/review",
                    "reviews/operations/received",
                    "reviews/integration/received",
                ],
                &[("report_retries", 0)],
            ),
        ],
        &[],
    );
    for lane in ["correctness", "security_data"] {
        view.steps.push(RunStepDetail {
            status: Status::Running,
            node_path: path(&format!("{prefix}/reviews/{lane}/review/{lane}")),
            ..Default::default()
        });
    }
    let plan = Upcoming::from_view(&view);
    let collect = step(&plan, "mergeability/mergeability/collect/collect");
    assert!(collect.after_join.is_some());
    assert_eq!(plan.steps.first(), Some(collect));
    assert!(
        plan.loops
            .iter()
            .any(|r| r.limit == Some(1) && r.remaining == Some(1)),
        "{:?}",
        plan.loops
    );
    assert!(
        plan.loops
            .iter()
            .any(|r| r.limit == Some(3) && r.remaining == Some(1)),
        "{:?}",
        plan.loops
    );
    assert!(plan.choices.iter().any(|c| c.condition.contains("HOLD")));
    assert!(!step(&plan, "approve_major/approve_major").required);
}

#[test]
fn local_gate_sees_revision_and_approval_routes() {
    let mut view = run(
        saved("builtin/local-feature"),
        vec![frame("", &["ticket_approval"], &[])],
        &["ticket_approval/ticket_approval"],
    );
    view.steps[0].status = Status::NeedsApproval;
    let plan = Upcoming::from_view(&view);
    assert!(plan.actions[0].pending);
    assert!(
        plan.choices
            .iter()
            .any(|c| c.condition.contains("changes to the ticket") && c.to == path("groom"))
    );
    assert!(
        plan.choices
            .iter()
            .any(|c| c.condition.contains("approve the ticket") && c.to == path("checks"))
    );
}

#[test]
fn duplicate_targets_and_a_closed_cycle_without_success_are_bounded() {
    let diagram = draw(
        r#"
id: cycle
initial: one
states:
  one:
    invoke:
      id: work
      src: bruk.agent
      onDone:
        - description: First reason
          guard: {type: bruk.when, params: {expr: "event.output.value == 1"}}
          target: two
        - description: Another reason
          target: two
  two:
    invoke: {id: again, src: bruk.gate, onDone: {target: one}}
"#,
    );
    let view = run(diagram, vec![frame("", &["one"], &[])], &["one/work"]);
    let plan = Upcoming::from_view(&view);
    assert_eq!(plan, Upcoming::from_view(&view));
    assert_eq!(plan.loops.len(), 1);
    assert_eq!(plan.loops[0].remaining, None);
    assert_eq!(plan.steps.len(), 1);
    assert!(!plan.steps[0].required);
    assert_eq!(plan.steps[0].conditions, ["First reason", "Another reason"]);
}

#[test]
fn only_a_redacted_literal_from_the_saved_definition_can_assign_future_work() {
    let mut chart = saved("builtin/fix-issue");
    let polish = |chart: &Diagram| {
        chart
            .cards
            .iter()
            .flat_map(|c| &c.invocations)
            .find(|c| c.id == "polish")
            .unwrap()
            .agent
            .clone()
    };
    assert_eq!(polish(&chart).as_deref(), Some("implementer"));
    chart.redact(&|word| word.replace("implementer", "[redacted]"));
    let view = run(
        chart,
        vec![
            frame("", &["fix"], &[]),
            frame("fix/fix_loop", &["test"], &[]),
        ],
        &["fix/fix_loop/test/run_tests"],
    );
    assert_eq!(
        step(&Upcoming::from_view(&view), "polish/polish")
            .agent
            .as_deref(),
        Some("[redacted]")
    );
    let mut legacy = serde_json::to_value(view.chart.unwrap()).unwrap();
    for card in legacy["cards"].as_array_mut().unwrap() {
        for call in card["invocations"].as_array_mut().unwrap() {
            call.as_object_mut().unwrap().remove("agent");
        }
    }
    let old: Diagram = serde_json::from_value(legacy).unwrap();
    assert_eq!(polish(&old), None);
}

#[test]
fn a_pending_decision_keeps_its_condition_and_a_skip_is_not_a_previous_try() {
    let chart = draw(
        r#"
id: delivery
initial: review
states:
  review:
    invoke:
      id: decision
      src: bruk.gate
      onDone:
        - description: You request changes
          guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: revise
        - description: You approve the note
          target: check
  revise:
    invoke: {id: revise, src: bruk.shell, onDone: {target: review}}
  check:
    meta: {bruk: {story: {next: check the approved note}}}
    invoke: {id: check, src: bruk.shell, onDone: {target: done}}
  done: {type: final}
"#,
    );
    let mut view = run(chart, vec![frame("", &["review"], &[])], &[]);
    view.execution_state = RunExecutionState::NeedsApproval;
    view.steps = vec![
        RunStepDetail {
            title: "Check the note".into(),
            node_path: path("check/check"),
            status: Status::Skipped,
            ..Default::default()
        },
        RunStepDetail {
            title: "Review the note".into(),
            node_path: path("review/decision"),
            status: Status::NeedsApproval,
            ..Default::default()
        },
    ];
    let d = crate::run_description::Description::from_view(&view);
    let next = d.story(&view, 1).next;
    assert_eq!(
        next.text(),
        "If you approve the note, the workflow can check the approved note."
    );
    let check = step(&d.upcoming, "check/check");
    assert!(check.required); // Required for success, once the operator agrees.
    assert_eq!(check.conditions, ["You approve the note"]);
    assert_eq!(
        next.words
            .iter()
            .find_map(|w| w.link.as_ref())
            .unwrap()
            .status,
        "Possible"
    );
}

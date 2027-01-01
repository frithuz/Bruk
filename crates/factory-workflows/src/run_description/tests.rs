use super::*;
use crate::{
    RunStepDetail, StepAgentInfo, ToolStatusTone,
    chart::diagram::Diagram,
    route::{Outcome, ResultKind, Taken},
    run_facts::{Moment, RunFact, Timing},
    transcript::EntryRecord,
};

fn record(view: &mut View, row: usize, id: &str, tick: u64, timing: Timing) {
    view.facts.apply(
        &view.steps,
        &RunFact::TimingV1 {
            at: Moment {
                unix_ms: tick as i64,
                segment: 1,
                tick_ms: tick,
            },
            row,
            attempt: id.into(),
            change: timing,
        },
    );
}
fn start(view: &mut View, row: usize, id: &str, tick: u64, lane: Option<&str>) {
    record(
        view,
        row,
        id,
        tick,
        Timing::Start {
            lanes: lane.map(|s| s.parse().unwrap()).into_iter().collect(),
            configured_agent: None,
        },
    );
}
fn end(view: &mut View, row: usize, id: &str, tick: u64, status: Status) {
    record(
        view,
        row,
        id,
        tick,
        Timing::End {
            status,
            duration_ms: None,
        },
    );
}
fn agent(path: &str, name: &str) -> RunStepDetail {
    RunStepDetail {
        status: Status::Running,
        step_kind: "agent_task".into(),
        title: "Review".into(),
        node_path: path.parse().unwrap(),
        agent: StepAgentInfo {
            provider: "Codex".into(),
            agent_name: name.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}
fn meta(id: &str) -> Box<EntryRecord> {
    let mut entry = EntryRecord::new(EntryId::new_v4());
    entry.attempt = id.into();
    Box::new(entry)
}
fn call(id: &str) -> Entry {
    Entry::ToolCall {
        record: Some(meta(id)),
        verb: "Read".into(),
        target: "file".into(),
        status_text: "Done".into(),
        status_tone: ToolStatusTone::Success,
        output_lines: vec![],
        expanded: false,
    }
}
#[test]
fn reusing_a_row_keeps_the_old_worker_and_only_its_own_calls_and_failure() {
    let mut view = View {
        steps: vec![agent("a/check", "Reviewer")],
        ..Default::default()
    };
    start(&mut view, 0, "first", 8, None);
    end(&mut view, 0, "first", 15, Status::Failed);
    view.steps[0].agent.agent_name = "Architect".into();
    start(&mut view, 0, "again", 21, None);
    let child = call("first");
    let failure = Entry::Failure {
        record: Some(meta("first")),
        message: "no access".into(),
    };
    let failed = failure.id();
    view.steps[0].transcript = vec![
        call("first"),
        Entry::Subagent {
            record: Some(meta("first")),
            run: crate::workflow_run::StepSubagentRun {
                entries: vec![child.clone(), child],
                ..Default::default()
            },
        },
        failure,
        call("again"),
    ];
    let described = Description::from_view(&view);
    let [old, current] = described.visits.as_slice() else {
        panic!()
    };
    assert_eq!(old.actor.as_deref(), Some("Codex (Reviewer)"));
    assert_eq!(current.actor.as_deref(), Some("Codex (Architect)"));
    assert_eq!((old.label(), current.label()), ("Failed", "Running"));
    assert_eq!((old.failure, current.failure), (failed, None));
    assert_eq!((old.calls, current.calls, described.calls), (2, 1, 3));
    assert_eq!(old.record(&view).unwrap().active_ms, Some(7));
    assert_eq!(described.entries.len(), 5);
    assert_eq!(
        described
            .entries
            .iter()
            .filter_map(|l| l.get(&view))
            .filter(|e| matches!(e, Entry::ToolCall { .. }))
            .count(),
        3
    );
    let loaded: View = serde_json::from_str(&serde_json::to_string(&view).unwrap()).unwrap();
    assert_eq!(described, Description::from_view(&loaded));
}

#[test]
fn pathless_legacy_visits_have_no_invented_links_timing_or_parallelism() {
    let mut view = View {
        steps: vec![
            agent("", "Planner"),
            agent("", "Planner"),
            agent("p/i", "Planner"),
            agent("q/i", "Planner"),
            RunStepDetail::default(),
        ],
        ..Default::default()
    };
    view.steps[0].status = Status::Skipped;
    view.steps[1].transcript.push(Entry::Failure {
        record: None,
        message: "error".into(),
    });
    view.steps[2].status = Status::Done;
    let described = Description::from_view(&view);
    assert_eq!(described.steps.len(), 4);
    assert_eq!(described.visits[0].label(), "Skipped");
    view.steps[2].status = Status::WaitingForAnswers;
    let asking = Description::from_view(&view);
    assert_eq!(asking.visits[2].responsible(), Some("You"));
    assert_eq!(asking.visits[2].actor.as_deref(), Some("Codex"));
    assert!(described.visits.iter().all(|v| v.failure.is_none()
        && !v.parallel
        && v.record(&view).is_none()
        && v.files(&view).is_none()));
}

#[test]
fn operation_status_does_not_follow_a_nonzero_exit_decline_or_repeat_alone() {
    let mut view = View {
        steps: vec![agent("check/i", "Planner")],
        ..Default::default()
    };
    for (i, id) in ["a", "b"].iter().enumerate() {
        start(&mut view, 0, id, 10 * i as u64, None);
        end(&mut view, 0, id, 10 * i as u64 + 10, Status::Done);
        view.facts.route.outcomes.push(Outcome {
            attempt: id.to_string(),
            path: view.steps[0].node_path.clone(),
            result: ResultKind::Completed,
            exit_code: (i == 0).then_some(1),
            choice: (i == 1).then(|| "decline".to_string()),
        });
    }
    let described = Description::from_view(&view);
    assert_eq!(described.steps[0].visits, [0, 1]);
    assert!(
        described
            .visits
            .iter()
            .all(|v| v.label() == "Done" && !v.parallel && v.returned_by.is_none())
    );
    assert_eq!(described.visits[0].consequence.exit_code, Some(1));
    assert_eq!(
        described.visits[1].consequence.choice.as_deref(),
        Some("decline")
    );
}

#[test]
fn implement_feature_groups_the_repair_and_repeated_reviewers_at_their_full_paths() {
    let catalog = crate::BrukCatalog::load_for_project(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    );
    let frozen = catalog.charts.freeze("project/implement-feature").unwrap();
    let diagram = Diagram::frozen(&frozen, &catalog.charts.registry).unwrap();
    let repair = diagram
        .cards
        .iter()
        .find(|card| card.path.to_string() == "test_green")
        .unwrap()
        .edges
        .iter()
        .find(|e| e.targets.iter().any(|p| p.to_string() == "green"))
        .unwrap()
        .index
        .unwrap();
    let mut view = View {
        chart: Some(diagram),
        steps: vec![
            agent("green/green", "Coder"),
            agent("test_green/test_green", "Tester"),
        ],
        ..Default::default()
    };
    start(&mut view, 0, "a", 1, None);
    end(&mut view, 0, "a", 9, Status::Done);
    start(&mut view, 1, "b", 9, None);
    end(&mut view, 1, "b", 14, Status::Done);
    view.facts.route.taken.push(Taken {
        frame: NodePath::new(),
        edge: repair,
        attempt: Some("b".into()),
        invocation: None,
        join: None,
    });
    start(&mut view, 0, "c", 14, None);
    end(&mut view, 0, "c", 20, Status::Done);
    let parent = "mergeability/mergeability/reviews";
    let lanes = view
        .chart
        .as_ref()
        .unwrap()
        .scope(&"mergeability/mergeability".parse().unwrap())
        .1
        .cards
        .iter()
        .filter(|c| c.lane)
        .map(|c| c.path.id().unwrap().to_string())
        .collect::<Vec<_>>();
    for round in 0..2 {
        for (n, lane) in lanes.iter().enumerate() {
            let path = format!("{parent}/{lane}");
            let row = view.steps.len();
            view.steps
                .push(agent(&format!("{path}/review/{lane}"), lane));
            let id = format!("{round}-{n}");
            start(&mut view, row, &id, 21 + 10 * round + n as u64, Some(&path));
            end(&mut view, row, &id, 30 + 10 * round, Status::Done);
        }
    }
    let described = Description::from_view(&view);
    assert_eq!(described.steps.len(), 6);
    assert_eq!(described.steps[0].visits, [0, 2]);
    assert!(
        described.visits[2]
            .returned_by
            .as_ref()
            .unwrap()
            .contains("one repair")
    );
    for step in &described.steps[2..] {
        assert_eq!(step.visits.len(), 2);
        assert!(step.part.is_some());
        for &i in &step.visits {
            let visit = &described.visits[i];
            assert!(visit.parallel);
            assert_eq!(visit.record(&view).unwrap().lanes.len(), 1);
        }
    }
}

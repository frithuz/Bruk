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
    let brief = described.story(&view, 45);
    let whole = described.story_with_history(&view, 45, true);
    assert!(brief.expandable);
    assert!(
        brief
            .past
            .text()
            .contains("Build it, tests first — 3 completed, 1 sent work back"),
        "{brief:?}"
    );
    assert!(brief.past.text().contains("one repair"), "{brief:?}");
    assert_eq!(
        whole.past.words.iter().filter(|w| w.link.is_some()).count(),
        11
    );
    assert!(brief.past.words.iter().filter(|w| w.link.is_some()).count() <= 4);
    for step in &described.steps[2..] {
        assert_eq!(step.visits.len(), 2);
        assert!(step.part.is_some());
        for &i in &step.visits {
            let visit = &described.visits[i];
            assert!(visit.parallel);
            assert_eq!(visit.record(&view).unwrap().lanes.len(), 1);
        }
    }
    view.facts.route.outcomes.push(Outcome {
        attempt: "b".into(),
        path: view.steps[1].node_path.clone(),
        result: ResultKind::Completed,
        exit_code: Some(100),
        choice: None,
    });
    let recorded_status = |v: &View| Description::from_view(v).visits[1].label();
    assert_eq!(recorded_status(&view), "Didn’t pass");
    view.facts.route.outcomes[0].exit_code = Some(126);
    assert_eq!(recorded_status(&view), "Done");
    view.facts.route.outcomes[0].exit_code = Some(100);
    let edge = view
        .chart
        .as_mut()
        .unwrap()
        .cards
        .iter_mut()
        .flat_map(|c| &mut c.edges)
        .find(|e| e.index == Some(repair))
        .unwrap();
    edge.guard = Some("event.output.exit_code == 100 || context.retry".into());
    assert_eq!(recorded_status(&view), "Done");
}

fn fix_story(code: i64) -> View {
    use crate::{
        catalog::{Catalog, builtins},
        registry::Registry,
        route::Frame,
    };
    let catalog = Catalog::load(None, &builtins(), &[], Registry::default());
    let diagram = Diagram::frozen(
        &catalog.freeze("builtin/fix-issue").unwrap(),
        &catalog.registry,
    )
    .unwrap();
    let mut r = View {
        execution_state: crate::RunExecutionState::Running,
        chart: Some(diagram),
        ..Default::default()
    };
    let implement = "fix/fix_loop/implement/implement";
    let tests = "fix/fix_loop/test/run_tests";
    let mut first = agent(implement, "Worker");
    first.title = "Implement fix".into();
    r.steps = vec![
        first.clone(),
        RunStepDetail {
            title: "Run tests".into(),
            step_kind: "shell_command".into(),
            status: Status::Running,
            node_path: tests.parse().unwrap(),
            ..Default::default()
        },
        first,
    ];
    let frame: crate::NodePath = "fix/fix_loop".parse().unwrap();
    let (_, card) = r
        .chart
        .as_ref()
        .unwrap()
        .resolve(&r.steps[1].node_path)
        .unwrap();
    let edge = card
        .edges
        .iter()
        .find(|e| {
            if matches!(code, 126 | 127) {
                e.note.as_deref().is_some_and(|n| n.contains("126"))
            } else {
                e.counter.is_some()
            }
        })
        .unwrap()
        .index
        .unwrap();
    start(&mut r, 0, "make", 100, None);
    end(&mut r, 0, "make", 200, Status::Done);
    start(&mut r, 1, "check", 201, None);
    end(&mut r, 1, "check", 300, Status::Done);
    r.steps[0].status = Status::Done;
    r.steps[1].status = Status::Done;
    r.facts.route.outcomes.push(Outcome {
        attempt: "check".into(),
        path: tests.parse().unwrap(),
        result: ResultKind::Completed,
        exit_code: Some(code),
        choice: None,
    });
    r.facts.route.taken.push(Taken {
        frame: frame.clone(),
        invocation: None,
        edge,
        attempt: Some("check".into()),
        join: None,
    });
    r.facts.route.frames = vec![
        Frame {
            active: vec!["fix".parse().unwrap()],
            ..Default::default()
        },
        Frame {
            path: frame,
            active: vec!["implement".parse().unwrap()],
            counters: [("attempt".into(), 2)].into_iter().collect(),
            ..Default::default()
        },
    ];
    if matches!(code, 126 | 127) {
        r.steps.pop();
        r.facts.route.frames[1].active = vec!["report".parse().unwrap()];
    } else {
        start(&mut r, 2, "repair", 310, None);
        r.active_step_index = 2;
    }
    r
}

#[test]
fn story_on_the_second_fix_matches_the_actual_check_and_active_counter() {
    let view = fix_story(1);
    let d = Description::from_view(&view);
    let s = d.story(&view, 300310);
    assert_eq!(
        s.past.text(),
        "Codex wrote the fix, but the tests didn’t pass."
    );
    assert!(
        s.now.text().contains("Codex is writing the fix again."),
        "{s:?}"
    );
    assert!(s.now.text().contains("5 minutes so far."));
    assert!(!s.now.text().contains("Reason for this try"));
    assert!(s.next.text().contains("If the tests pass"), "{s:?}");
    assert!(s.now.text().contains("3 more tries remain."), "{s:?}");
    assert_eq!(s.past_range, Some((100, 300)));
    assert_eq!(s.since, Some(310));
    assert!(
        s.next
            .text()
            .contains("run the tests against the fix again"),
        "{s:?}"
    );
    assert!(s.next.text().contains("126 or 127"), "{s:?}");
    assert!(s.next.text().contains("Another possible outcome"), "{s:?}");
    assert!(s.next.text().contains("Review"), "{s:?}");
    assert!(!s.past.text().contains("Meanwhile"));
    let mut no_counts = view.clone();
    no_counts.facts.route.frames[1].counters.clear();
    assert!(
        !Description::from_view(&no_counts)
            .story(&no_counts, 400)
            .now
            .text()
            .contains("tries remain")
    );
}

#[test]
fn a_bypassed_repair_and_an_unknown_exit_are_not_failed_tests() {
    for code in [126, 127] {
        let r = fix_story(code);
        let s = Description::from_view(&r).story(&r, 300);
        assert!(s.past.text().contains("repairs are skipped"), "{s:?}");
        assert!(!s.past.text().contains("tests didn’t pass"));
        assert!(!s.next.text().contains("write the fix again"));
    }
    let mut r = fix_story(9);
    r.facts.route.taken.clear();
    r.facts.route.frames.clear();
    let s = Description::from_view(&r).story(&r, 400);
    assert!(!s.past.text().contains("didn’t pass"));
    assert!(!s.now.text().contains("tries remain"));
}

#[test]
fn use_measured_overlap_not_adjacency_and_join_consecutive_work_by_actor() {
    let mut r = View {
        steps: vec![agent("first/a", "A"), agent("second/b", "A")],
        ..Default::default()
    };
    start(&mut r, 0, "first", 100, None);
    start(&mut r, 1, "second", 200, None);
    end(&mut r, 0, "first", 300, Status::Done);
    end(&mut r, 1, "second", 401, Status::Done);
    let story = |r: &View| Description::from_view(r).story(r, 600).past.text();
    assert!(story(&r).contains("Meanwhile"));
    r.facts.tries[1].intervals[0].start.tick_ms = 300;
    assert!(!story(&r).contains("Meanwhile"));
    let mut r = fix_story(0);
    r.steps.remove(1);
    r.steps[0].node_path = r.steps[1].node_path.clone();
    r.facts.tries.clear();
    start(&mut r, 0, "first", 20, None);
    end(&mut r, 0, "first", 30, Status::Done);
    start(&mut r, 1, "second", 40, None);
    end(&mut r, 1, "second", 50, Status::Done);
    assert!(story(&r).contains("finished on the second try"));
    assert_eq!(
        Description::from_view(&r)
            .story_with_history(&r, 600, true)
            .past
            .text(),
        "Codex wrote the fix and wrote the fix again."
    );
}

#[test]
fn missing_or_awkward_words_fall_back_to_the_title_and_you_takes_are() {
    let mut r = fix_story(1);
    let mut d = Description::from_view(&r);
    d.visits[2].actor = Some("You".into());
    assert!(
        d.story(&r, 500)
            .now
            .text()
            .starts_with("You are writing the fix again.")
    );
    let diagram = r.chart.as_mut().unwrap();
    let card = diagram
        .definitions
        .values_mut()
        .flat_map(|def| def.cards.iter_mut())
        .find(|card| card.title == "Implement fix")
        .unwrap();
    card.story.doing = Some("DO THIS! Then share it.".into());
    card.story.done = Some("Write the fix".into());
    let s = d.story(&r, 500);
    assert!(s.now.text().contains("You are working on “Implement fix”"));
    assert!(s.past.text().contains("Codex finished “Implement fix”"));
    assert!(
        d.headline(&r)
            .text
            .starts_with("You are working on “Implement fix”")
    );
    r.chart = None;
    assert!(d.story(&r, 500).now.text().contains("Implement fix"));
}

#[test]
fn a_hundred_incidents_keep_the_latest_reason_and_expand_to_every_decision() {
    let mut view = View::default();
    for i in 0..100 {
        let mut row = agent(&format!("group/step{i}"), "Maker");
        row.status = [
            Status::Done,
            Status::Skipped,
            Status::Failed,
            Status::Stopped,
        ][i % 4];
        row.title = format!("Check {i}");
        if row.status == Status::Failed {
            row.transcript.push(Entry::Failure {
                record: None,
                message: format!("Problem {i}"),
            });
        }
        view.steps.push(row);
    }
    let mut d = Description::from_view(&view);
    for (i, v) in d.visits.iter_mut().enumerate().step_by(4) {
        v.consequence.choice = Some(format!("Answer {i}"));
        v.consequence.sent_back = true;
    }
    let brief = d.story(&view, 0);
    let text = brief.past.text();
    assert!(brief.expandable);
    assert!(text.starts_with("Earlier — 24 completed, 24 failed, 24 skipped, 24 stopped, 24 sent work back, 24 decisions"), "{text}");
    assert!(text.contains("Problem 94"), "{text}");
    assert!(!text.contains("Answer 92"));
    assert!(text.contains("Answer 96"));
    assert_eq!(
        brief.past.words.iter().filter(|w| w.link.is_some()).count(),
        4
    );
    let full = d.story_with_history(&view, 0, true);
    let ids: Vec<_> = full
        .past
        .words
        .iter()
        .filter_map(|w| w.link.as_ref().map(|l| l.target.clone()))
        .collect();
    assert_eq!(
        ids,
        d.visits
            .iter()
            .map(|v| story::Target::Try(v.id.clone()))
            .collect::<Vec<_>>()
    );
    assert_eq!(full.past.text().matches("Answer ").count(), 25);
    assert_eq!(full.now, brief.now);
}

#[test]
fn third_try_keeps_both_failed_checks_in_the_tally() {
    let mut view = View::default();
    for i in 0..3 {
        if i != 0 {
            let mut fix = agent("repair/work", "Maker");
            fix.title = "Repair".into();
            fix.status = Status::Done;
            view.steps.push(fix);
        }
        let mut row = agent("tests/run", "Tests");
        row.title = "The tests".into();
        row.status = if i == 2 { Status::Done } else { Status::Failed };
        view.steps.push(row);
    }
    let mut d = Description::from_view(&view);
    d.visits[4].consequence.route = Some("The tests pass".into());
    let s = d.story(&view, 0);
    assert!(s.past.text().contains("passed on the third try"), "{s:?}");
    assert!(s.past.text().contains("2 failed"));
    assert!(s.past.text().contains("Repair"));
    assert_eq!(s.past.words.iter().filter(|w| w.link.is_some()).count(), 2);
}

#[test]
fn skipped_branches_count_separately_and_leave_the_real_route_intact() {
    let catalog = crate::BrukCatalog::load_for_project(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    );
    let frozen = catalog.charts.freeze("project/implement-feature").unwrap();
    let diagram = Diagram::frozen(&frozen, &catalog.charts.registry).unwrap();
    let mut view = View {
        chart: Some(diagram),
        execution_state: crate::RunExecutionState::Running,
        ..Default::default()
    };
    for path in [
        "green/green",
        "green_failed/green_failed",
        "mergeability/mergeability",
    ] {
        let mut s = agent(path, "Claude");
        s.status = Status::Skipped;
        s.skipped_by = Some("challenge".parse().unwrap());
        view.steps.push(s);
    }
    view.steps.push(agent("green/green", "Claude"));
    start(&mut view, 3, "first", 2, None);
    end(&mut view, 3, "first", 4, Status::Done);
    start(&mut view, 3, "repair", 5, None);
    let d = Description::from_view(&view);
    assert_eq!(
        d.visits.iter().map(Visit::occurrence).collect::<Vec<_>>(),
        ["Skip 1", "Skip 1", "Skip 1", "Try 1", "Try 2"]
    );
    assert_eq!(d.steps[0].tries, 2);
    let plan = map::Plan::new(&view, &d);
    assert_eq!(plan.simple, None);
    assert_eq!(plan.bypasses, [1, 2]);
    let time = timeline::Timeline::new(&view, &d, Some(0), 10);
    assert!(time.untimed.is_empty());
    let brief = d.story(&view, 10);
    assert!(brief.past.text().contains("3 skips"));
    assert_eq!(
        d.story_with_history(&view, 10, true)
            .past
            .text()
            .matches("was skipped")
            .count(),
        3
    );
    view.steps[2].node_path = "unavailable/sub".parse().unwrap();
    let d = Description::from_view(&view);
    assert_eq!(
        map::Plan::new(&view, &d).simple,
        Some(map::Simple::Recorded)
    );
}

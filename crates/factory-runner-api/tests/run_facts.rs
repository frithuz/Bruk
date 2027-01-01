use factory_runner_api::{RunnerEvent, apply_runner_event_to_view_data, run_view_from_history};
use factory_workflows::{
    RunExecutionState, RunStepStatus, WorkflowRunViewData,
    run_facts::{Moment, RunFact, Timing, WaitingFor},
};

fn moment(min: u64, segment: u64) -> Moment {
    Moment {
        // The system clock rolls back while the step runs.
        unix_ms: (segment as i64 * 86400 - min as i64 * 60) * 1000,
        segment,
        tick_ms: min * 60_000,
    }
}

fn event(row: usize, attempt: &str, at: Moment, change: Timing) -> RunnerEvent {
    RunnerEvent::Recorded {
        fact: Box::new(RunFact::TimingV1 {
            row,
            attempt: attempt.into(),
            at,
            change,
        }),
    }
}

fn start(row: usize, attempt: &str, at: Moment) -> RunnerEvent {
    event(
        row,
        attempt,
        at,
        Timing::Start {
            lanes: vec!["check/design".parse().unwrap()],
            configured_agent: Some("builtin/reviewer".into()),
        },
    )
}

fn end(row: usize, attempt: &str, at: Moment) -> RunnerEvent {
    event(
        row,
        attempt,
        at,
        Timing::End {
            status: RunStepStatus::Done,
            duration_ms: Some(45),
        },
    )
}

fn check(events: &[RunnerEvent]) -> WorkflowRunViewData {
    let mut view = WorkflowRunViewData::starting("app", "test", 1);
    let mut replay = vec![];
    for e in events {
        apply_runner_event_to_view_data(&mut view, e);
        let json = e.to_history_json().unwrap();
        replay.push(RunnerEvent::from_history_json(&json).unwrap());
    }
    let rebuilt = run_view_from_history("app", "test", 1, &replay);
    assert_eq!(rebuilt, view);
    assert_eq!(
        view,
        serde_json::from_str(&serde_json::to_string(&view).unwrap()).unwrap()
    );
    view
}

fn step(row: usize) -> RunnerEvent {
    RunnerEvent::StepStarted {
        step_index: row,
        node_path: format!("first/inner/check/{row}/inspect").parse().unwrap(),
        step_id: "inspect".into(),
        title: "Inspect".into(),
        actor_badge: "Reviewer".into(),
        attempt: None,
        max_attempts: None,
        agent_info: Default::default(),
        git_info: Default::default(),
    }
}

#[test]
fn elapsed_ignores_rollback_overlap_and_other_lanes() {
    let at = |m| moment(m, 1);
    let waiting = |minute| {
        event(
            0,
            "a",
            at(minute),
            Timing::Wait {
                reason: WaitingFor::Questions,
            },
        )
    };
    let view = check(&[
        step(0),
        start(0, "a", at(0)),
        step(1),
        start(1, "b", at(0)),
        waiting(2),
        waiting(3),
        start(0, "a", at(12)),
        waiting(15),
        start(0, "a", at(35)),
        end(0, "a", at(36)),
        end(1, "b", at(36)),
        step(0),
        start(0, "retry", at(37)),
        end(0, "retry", at(40)),
    ]);
    let tries = &view.facts.tries;
    assert_eq!(tries.len(), 3);
    assert_eq!(tries[0].started_ms, Some(at(0).unix_ms));
    assert_eq!(tries[0].first_wait_ms, Some(at(2).unix_ms));
    assert_eq!(tries[0].ended_ms, Some(at(36).unix_ms));
    assert_eq!(tries[0].active_ms, Some(360_000));
    assert_eq!(tries[0].duration_ms, Some(45));
    assert_eq!(tries[0].intervals.len(), 5);
    assert_eq!(tries[0].continuations.len(), 2);
    assert_eq!(tries[1].active_ms, Some(36 * 60_000));
    assert_eq!(tries[2].ordinal, 2);
    assert_eq!(tries[2].active_ms, Some(180_000));
}

#[test]
fn reopened_overnight_stopped_or_missing_an_end() {
    let waiting = event(
        0,
        "gate",
        moment(1, 1),
        Timing::Wait {
            reason: WaitingFor::Review,
        },
    );
    let boundary = |status| RunnerEvent::Recorded {
        fact: Box::new(RunFact::SegmentEndV1 {
            at: moment(3, 1),
            status,
        }),
    };
    let view = check(&[
        step(0),
        start(0, "gate", moment(0, 1)),
        waiting.clone(),
        boundary(RunExecutionState::Frozen),
        start(0, "gate", moment(0, 2)),
        end(0, "gate", moment(2, 2)),
    ]);
    assert_eq!(view.facts.tries[0].active_ms, Some(180_000));
    assert_eq!(
        view.facts.tries[0].intervals[2].wait,
        Some(WaitingFor::Hold)
    );
    let view = check(&[
        step(0),
        start(0, "gate", moment(0, 1)),
        waiting,
        boundary(RunExecutionState::Stopped),
    ]);
    assert_eq!(view.facts.tries[0].outcome, Some(RunStepStatus::Stopped));
    assert_eq!(view.facts.tries[0].active_ms, Some(60_000));
    let view = check(&[
        step(0),
        start(0, "old", moment(0, 1)),
        start(0, "old", moment(0, 2)),
        end(0, "old", moment(1, 2)),
    ]);
    assert_eq!(view.facts.tries[0].active_ms, None);
    assert!(view.facts.tries[0].interrupted);
    assert!(check(&[step(0)]).facts.is_empty());
    let legacy: WorkflowRunViewData = serde_json::from_str("{}").unwrap();
    assert!(legacy.facts.is_empty());
}

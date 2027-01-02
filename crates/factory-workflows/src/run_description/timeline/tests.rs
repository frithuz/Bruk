use super::*;
use crate::{
    RunStepDetail, RunStepStatus as Status, StepAgentInfo,
    run_facts::{Moment, RunFact, Timing},
};

fn fixture() -> View {
    let steps = ["Red", "Green", "Red", "Red"]
        .iter()
        .enumerate()
        .map(|(i, name)| RunStepDetail {
            title: format!("Task {i}"),
            node_path: format!("run/task{i}").parse().unwrap(),
            agent: StepAgentInfo {
                provider: "Codex".into(),
                agent_name: (*name).into(),
                ..Default::default()
            },
            step_kind: "agent_task".into(),
            status: Status::Running,
            ..Default::default()
        })
        .collect();
    View {
        steps,
        execution_state: Run::Running,
        ..Default::default()
    }
}
fn event(r: &mut View, row: usize, at: u64, change: Timing) {
    r.facts.apply(
        &r.steps,
        &RunFact::TimingV1 {
            at: Moment {
                unix_ms: at as i64,
                segment: 1,
                tick_ms: at,
            },
            row,
            attempt: row.to_string(),
            change,
        },
    );
}
fn start(r: &mut View, i: usize, at: u64) {
    event(
        r,
        i,
        at,
        Timing::Start {
            configured_agent: None,
            lanes: vec![],
        },
    );
}
fn end(r: &mut View, i: usize, at: u64) {
    event(
        r,
        i,
        at,
        Timing::End {
            status: Status::Done,
            duration_ms: None,
        },
    );
}
fn read(r: &View, now: i64) -> Timeline {
    Timeline::new(r, &Description::from_view(r), None, now)
}

#[test]
fn parallel_work_keeps_actor_order_and_minimum_labels_dont_collide() {
    let mut r = fixture();
    start(&mut r, 2, 100);
    start(&mut r, 1, 100);
    start(&mut r, 0, 110);
    start(&mut r, 3, 111);
    r.facts.tries[3].configured_agent = Some("Other".into());
    end(&mut r, 0, 111);
    end(&mut r, 3, 112);
    let t = read(&r, 300);
    assert_eq!(
        t.rows.iter().map(|r| r.actor.label()).collect::<Vec<_>>(),
        ["Red · Codex", "Green · Codex", "Red · Other · Codex"]
    );
    let row = &t.rows[0];
    let a = t.axis.as_ref().unwrap();
    let p = row.place(a, 400., 85.);
    assert_eq!(p[0].width, 400.);
    assert!(!p[0].minimum);
    assert!(p[1].minimum);
    assert_eq!(p[1].line, 1);
    assert_eq!(p[1].end - p[1].start, 2.);
    assert_eq!(row.bars[1].duration, 1);
    assert!(row.bars[0].live);
    assert_eq!(read(&r, 400).rows[0].bars[0].duration, 300);
}
#[test]
fn repeated_operator_waits_leave_only_the_recorded_work_for_the_agent() {
    let mut r = fixture();
    r.steps.truncate(1);
    start(&mut r, 0, 100);
    event(
        &mut r,
        0,
        200,
        Timing::Wait {
            reason: WaitingFor::Questions,
        },
    );
    event(
        &mut r,
        0,
        350,
        Timing::Wait {
            reason: WaitingFor::Dispatch,
        },
    );
    event(&mut r, 0, 450, Timing::Work);
    event(
        &mut r,
        0,
        500,
        Timing::Wait {
            reason: WaitingFor::Permission,
        },
    );
    event(&mut r, 0, 650, Timing::Work);
    end(&mut r, 0, 700);
    let t = read(&r, 700);
    assert_eq!(t.rows[1].actor, Actor::You);
    let durations = |i: usize| {
        t.rows[i]
            .bars
            .iter()
            .map(|b| b.duration)
            .collect::<Vec<_>>()
    };
    assert_eq!(durations(0), [100, 50, 50]);
    assert_eq!(durations(1), [150, 150]);
    assert!(
        t.rows
            .iter()
            .flat_map(|row| &row.bars)
            .all(|b| b.key.visit == VisitId::Attempt("0".into()))
    );
}
#[test]
fn an_overnight_hold_compresses_only_where_all_workers_are_idle() {
    let mut r = fixture();
    r.steps.truncate(2);
    start(&mut r, 0, 0);
    event(
        &mut r,
        0,
        10_000,
        Timing::Wait {
            reason: WaitingFor::Hold,
        },
    );
    start(&mut r, 1, 20_000);
    end(&mut r, 1, 7_200_000);
    event(&mut r, 0, 43_200_000, Timing::Work);
    end(&mut r, 0, 43_210_000);
    let t = read(&r, 43_210_000);
    let a = t.axis.unwrap();
    assert_eq!(
        a.gaps,
        [Gap {
            from: 7_200_000,
            to: 43_200_000
        }]
    );
    assert_eq!(a.position(a.last, 600.), 600.);
    assert_eq!(
        a.position(43_200_000, 600.) - a.position(7_200_000, 600.),
        18.
    );
    assert!(a.position(7_200_000, 600.) > 570.);
    let mut shared = a.clone();
    shared.compare_since(15_000_000);
    assert_eq!(
        shared.gaps,
        [Gap {
            from: 7_200_000,
            to: 15_000_000
        }]
    );
    assert_eq!(shared.position(shared.last, 600.), 600.);
    shared.compare_since(-5_000);
    assert!(shared.gaps.is_empty());
    assert_eq!(shared.position(shared.last / 2, 600.), 300.);
    assert_eq!(t.rows[0].bars.len(), 2);
    assert_eq!(t.rows[0].bars[1].duration, 10_000);
    r.facts.tries[1].intervals[0].end = None;
    assert!(read(&r, 43_210_000).axis.unwrap().gaps.is_empty());
}
#[test]
fn clock_changes_and_incomplete_runs_do_not_turn_into_long_or_negative_bars() {
    let mut r = fixture();
    start(&mut r, 0, 100);
    end(&mut r, 0, 200);
    start(&mut r, 1, 500);
    end(&mut r, 1, 600);
    r.facts.tries[0].intervals[0].end.as_mut().unwrap().unix_ms += 3_600_000;
    r.facts.tries[1].intervals[0].end.as_mut().unwrap().unix_ms = 300;
    start(&mut r, 2, 700);
    r.facts.interrupted();
    r.execution_state = Run::Interrupted;
    let t = read(&r, 1_000);
    assert_eq!(
        t.untimed.iter().map(|u| u.reason).collect::<Vec<_>>(),
        [
            Reason::ClockChanged,
            Reason::ClockChanged,
            Reason::Interrupted,
            Reason::Missing
        ]
    );
    assert_eq!(t.axis, None);
    r.execution_state = Run::Stopped;
    assert_eq!(read(&r, 1_500).through, None);
    r.facts.ended_ms = Some(800);
    assert_eq!(read(&r, 1_500).through, Some(800));
}

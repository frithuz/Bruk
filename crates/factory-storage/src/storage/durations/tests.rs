use super::super::tests::run_record;
use super::*;
use factory_workflows::{
    RunStepDetail,
    run_facts::{Moment, RunFact, RunFacts, Timing},
};
use std::time::{Duration, Instant};

fn path() -> NodePath {
    "build/fix/test".parse().unwrap()
}
const KIND: &str = "shell_command";

fn attempt(id: &str, active: u64) -> TryRecord {
    let mut facts = RunFacts::default();
    let step = RunStepDetail {
        step_kind: KIND.into(),
        node_path: path(),
        ..Default::default()
    };
    let mut record = |tick_ms: u64, change| {
        facts.apply(
            std::slice::from_ref(&step),
            &RunFact::TimingV1 {
                at: Moment {
                    unix_ms: 10_000 + tick_ms as i64,
                    segment: 1,
                    tick_ms,
                },
                row: 0,
                attempt: id.to_owned(),
                change,
            },
        );
    };
    record(
        0,
        Timing::Start {
            lanes: vec![],
            configured_agent: None,
        },
    );
    record(
        0,
        Timing::Wait {
            reason: WaitingFor::Questions,
        },
    );
    record(30_000, Timing::Work);
    record(
        30_000 + active / 2,
        Timing::Wait {
            reason: WaitingFor::Permission,
        },
    );
    record(60_000 + active / 2, Timing::Work);
    record(
        60_000 + active,
        Timing::End {
            status: RunStepStatus::Done,
            duration_ms: Some(60_000 + active),
        },
    );
    facts.tries.pop().unwrap()
}
fn saved(project: &Project, n: u32) -> PersistedWorkflowRun {
    let mut run = run_record(&format!("{}-{n}", project.id), project);
    run.run_number = n;
    run.view.facts.tries = vec![attempt("try", u64::from(n) * 1000)];
    run.view.facts.sequence = 9;
    run
}
fn key(project: &Project) -> Key {
    Key {
        project: project.id,
        workflow: "fix-issue".into(),
        excluded: "active".into(),
    }
}
fn sample(db: &ProjectDatabase, k: &Key) -> Option<Range> {
    db.past_durations(k, &[]).unwrap().get(&path(), KIND)
}

#[test]
fn repeated_waits_are_excluded_once_and_only_complete_measurements_qualify() {
    let t = attempt("one", 321);
    assert_eq!(measured(&t), Some(321));
    for s in [
        RunStepStatus::TimedOut,
        RunStepStatus::Stopped,
        RunStepStatus::Skipped,
        RunStepStatus::Running,
    ] {
        let mut ended = t.clone();
        ended.outcome = Some(s);
        assert_eq!(measured(&ended), None);
    }
    for spoil in [
        |t: &mut TryRecord| t.interrupted = true,
        |t: &mut TryRecord| t.outcome = None,
        |t: &mut TryRecord| t.intervals[1].end = None,
        |t: &mut TryRecord| t.intervals[2].end = None,
        |t: &mut TryRecord| t.intervals[3].start.tick_ms += 1,
        |t: &mut TryRecord| t.intervals[1].end.as_mut().unwrap().segment = 2,
        |t: &mut TryRecord| t.active_ms = Some(60_321),
        |t: &mut TryRecord| t.first_wait_ms = None,
        |t: &mut TryRecord| t.ended_ms = None,
        |t: &mut TryRecord| t.kind.clear(),
        |t: &mut TryRecord| t.path = Default::default(),
    ] {
        let mut bad = t.clone();
        spoil(&mut bad);
        assert_eq!(measured(&bad), None);
    }
    let mut fail = t.clone();
    fail.outcome = Some(RunStepStatus::Failed);
    assert_eq!(measured(&fail), Some(321));
}

#[test]
fn minimum_counts_distinct_runs_but_uses_each_try_and_the_stored_identity() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let a = db.register_project("a", "/a", "main", "").unwrap();
    let b = db.register_project("b", "/b", "main", "").unwrap();
    let mut first = saved(&a, 1);
    first.view.facts.tries.push(attempt("another", 9500));
    first.workflow_name = "Before a rename".into();
    db.save_workflow_run(&first).unwrap();
    db.save_workflow_run(&saved(&a, 2)).unwrap();
    db.save_workflow_run(&saved(&b, 3)).unwrap();
    let mut different = saved(&a, 4);
    different.workflow_id = "same-name".into();
    db.save_workflow_run(&different).unwrap();
    let mut renamed = saved(&a, 5);
    renamed.view.facts.tries[0].path = "build/fix/check".parse().unwrap();
    db.save_workflow_run(&renamed).unwrap();
    let mut moved = saved(&a, 6);
    moved.view.facts.tries[0].path = "build/other/test".parse().unwrap();
    db.save_workflow_run(&moved).unwrap();
    let mut changed = saved(&a, 7);
    changed.view.facts.tries[0].kind = "agent_task".into();
    db.save_workflow_run(&changed).unwrap();
    let k = key(&a);
    assert_eq!(sample(&db, &k), None);
    let third = saved(&a, 8);
    db.save_workflow_run(&third).unwrap();
    assert_eq!(
        sample(&db, &k),
        Some(Range {
            shortest_ms: 1000,
            longest_ms: 9500,
            runs: 3
        })
    );
    let excluded = db.duration_key(&third.id).unwrap().unwrap();
    assert_eq!(sample(&db, &excluded), None);
    assert_eq!(
        db.past_durations(&k, std::slice::from_ref(&third.id))
            .unwrap()
            .get(&path(), KIND),
        None
    );
    let checked = db.run_removal_impact(&third.id).unwrap();
    db.delete_reviewed_run(&checked).unwrap();
    assert_eq!(db.duration_key(&third.id).unwrap(), None);
    assert_eq!(sample(&db, &k), None);
}

#[test]
fn the_window_uses_finish_order_after_exclusion_and_before_matching_steps() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = db.register_project("a", "/a", "main", "").unwrap();
    for n in 1..=17 {
        let mut r = saved(&project, n);
        // All numbered runs through 14 finish together. A later
        // start, a live journal and an open run don't displace them.
        if n == 1 {
            r.finished_at = Some(1_700_000_999);
        }
        if n == 15 {
            r.started_at += 10_000;
            r.finished_at = Some(1_699_999_999);
        }
        if n == 16 {
            r.status = RunExecutionState::Paused;
        }
        if n == 12 {
            r.view.facts.tries[0].interrupted = true;
        }
        if n == 13 {
            r.view.facts.tries.clear();
        }
        db.save_workflow_run(&r).unwrap();
        if n == 17 {
            db.conn
                .execute(
                    "INSERT INTO workflow_journals VALUES(?1,?2,2,0,'{}')",
                    params![r.id, project.id as i64],
                )
                .unwrap();
        }
    }
    // Exclude 1, then take 14..3. 12 and 13 do not qualify.
    let k = db.duration_key(&saved(&project, 1).id).unwrap().unwrap();
    assert_eq!(
        sample(&db, &k),
        Some(Range {
            shortest_ms: 3000,
            longest_ms: 14_000,
            runs: 10
        })
    );
    let k = key(&project);
    assert_eq!(
        sample(&db, &k),
        Some(Range {
            shortest_ms: 1000,
            longest_ms: 14_000,
            runs: 10
        })
    );
}

#[test]
fn reads_twelve_of_a_thousand_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("bruk.db");
    let db = ProjectDatabase::open(&file).unwrap();
    let project = db.register_project("a", "/a", "main", "").unwrap();
    db.in_transaction(|| {
        for n in 1..=1_000 {
            let mut r = saved(&project, n);
            r.view.facts.tries.extend((1..10).map(|i| {
                let mut t = attempt(&i.to_string(), 700);
                t.path = path().child(&i.to_string());
                t
            }));
            db.save_workflow_run(&r)?;
        }
        Ok(())
    })
    .unwrap();
    drop(db);
    let db = ProjectDatabase::open(&file).unwrap();
    let begin = Instant::now();
    let result = sample(&db, &key(&project));
    let elapsed = begin.elapsed();
    eprintln!("Duration window, 1000 saved runs of ten tries each: {elapsed:?}");
    assert_eq!(
        result,
        Some(Range {
            shortest_ms: 989_000,
            longest_ms: 1_000_000,
            runs: RUN_WINDOW
        })
    );
    assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
}

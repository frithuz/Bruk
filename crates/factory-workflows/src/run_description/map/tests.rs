use super::*;
use crate::{
    BrukCatalog, RunExecutionState, chart::Document, projection::Projection, registry::Registry,
};
fn saved(name: &str) -> Diagram {
    if name == "builtin/fix-until-tests-pass" {
        return drawn(include_str!(
            "../../../builtins/charts/fix-until-tests-pass.yaml"
        ));
    }
    if name.starts_with("builtin/") {
        let c = crate::catalog::Catalog::load(
            None,
            &crate::catalog::builtins(),
            &[],
            Registry::default(),
        );
        return Diagram::frozen(&c.freeze(name).unwrap(), &c.registry).unwrap();
    }
    let catalog = BrukCatalog::load_for_project(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    );
    Diagram::frozen(
        &catalog.charts.freeze(name).unwrap(),
        &catalog.charts.registry,
    )
    .unwrap()
}
fn drawn(yaml: &str) -> Diagram {
    let doc = Document::parse(yaml).unwrap();
    Diagram::build(&doc, &Projection::build(&doc, &Registry::default()))
}
fn view(chart: Diagram) -> View {
    View {
        chart: Some(chart),
        execution_state: RunExecutionState::Running,
        ..Default::default()
    }
}
fn plan(chart: Diagram) -> Plan {
    let v = view(chart);
    Plan::new(&v, &Description::from_view(&v))
}
fn keys(p: &Plan, ids: &[usize]) -> String {
    ids.iter()
        .map(|&id| {
            let StepKey::Path(path) = &p.stops[id].key else {
                panic!()
            };
            path.id().unwrap()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn required_steps_and_repair_loops() {
    let fix = plan(saved("builtin/fix-issue"));
    assert_eq!(
        keys(&fix, &fix.main),
        "read_plan implement run_tests polish review_gate open_pr"
    );
    assert_eq!(
        fix.loops
            .iter()
            .filter_map(|l| l.info.limit)
            .collect::<Vec<_>>(),
        [5, 3]
    );
    let p = plan(saved("project/implement-feature"));
    assert!(p.simple.is_none());
    let arc = p.loops.iter().find(|l| l.info.limit == Some(2)).unwrap();
    assert_eq!(keys(&p, &arc.via), "correct_tests");
    assert_eq!(keys(&p, &[arc.origin, arc.target]), "green green");
    let c = &p.connections[p.link(arc.origin, arc.via[0]).unwrap()];
    assert!(c.decisions.len() >= 2);
    assert!(c.decisions.iter().any(|&i| {
        p.decisions[i]
            .effects
            .contains(&"Increment test_corrections".to_string())
    }));
    assert!(
        c.decisions
            .iter()
            .any(|&i| p.decisions[i].counter == Some(("test_corrections".into(), 2)))
    );
}

pub(super) fn verify(layout: &Layout) {
    let mut boxes = vec![];
    let mut ids = BTreeSet::new();
    for s in &layout.stations {
        assert!(ids.insert(s.id), "repeated {}", s.id);
        assert!(s.circle.w >= 40. && s.circle.h >= 40.);
        boxes.push(s.text);
    }
    boxes.extend(layout.captions.iter().map(|l| l.bounds));
    boxes.extend(layout.groups.iter().map(|g| g.bounds));
    for (i, &a) in boxes.iter().enumerate() {
        assert!(
            a.x >= 0.
                && a.y >= 0.
                && a.right() <= layout.width + 0.01
                && a.bottom() <= layout.height + 0.01,
            "outside {a:?}"
        );
        for &b in &boxes[..i] {
            assert!(!intersect(a, b), "labels {a:?} and {b:?}");
        }
        for s in &layout.stations {
            assert!(!intersect(a, s.circle), "label {a:?} and stop {s:?}");
        }
        for l in &layout.tracks {
            for segment in l.points.windows(2) {
                let (p, q) = (segment[0], segment[1]);
                assert!(p.x == q.x || p.y == q.y);
                let track = Rect {
                    x: p.x.min(q.x) - 5.,
                    y: p.y.min(q.y) - 5.,
                    w: (p.x - q.x).abs() + 10.,
                    h: (p.y - q.y).abs() + 10.,
                };
                assert!(
                    !intersect(a, track),
                    "label {a:?} and track {l:?} at {}",
                    layout.width
                );
            }
        }
    }
}
fn intersect(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

#[test]
fn labels_stay_clear_of_tracks_across_widths_and_typography() {
    for name in [
        "builtin/fix-issue",
        "builtin/fix-until-tests-pass",
        "project/implement-feature",
        "project/pr-mergeability",
    ] {
        let p = plan(saved(name));
        assert!(
            p.stops
                .iter()
                .enumerate()
                .all(|(id, s)| !s.required || p.main.contains(&id))
        );
        for width in [132., 310., 560., 880., 1200.] {
            for scale in [1., 1.4] {
                let m = Metrics {
                    width,
                    line: 19. * scale,
                    em: 15. * scale,
                };
                let layout = p.layout(m, &BTreeSet::new());
                assert_eq!(layout.stations.len(), p.stops.len());
                assert_eq!(layout, p.layout(m, &BTreeSet::new()));
                verify(&layout);
            }
        }
    }
}
fn synthetic(edges: &[Vec<usize>]) -> Diagram {
    use serde_json::json;
    let mut states = json!({});
    for (i, next) in edges.iter().enumerate() {
        let decisions = next
            .iter()
            .map(|n| json!({"target":format!("s{n}")}))
            .collect::<Vec<_>>();
        states[format!("s{i}")] =
            json!({"invoke":{"src":"bruk.shell","id":format!("work{i}"),"onDone":decisions}});
    }
    states[format!("s{}", edges.len())] = json!({"type":"final"});
    drawn(&json!({"id":"graph","initial":"s0","states":states}).to_string())
}
#[test]
fn successful_shortcuts_equal_branches_and_graphs_without_a_finish() {
    let longer = plan(synthetic(&[vec![1, 3], vec![2], vec![3], vec![4]]));
    assert_eq!(keys(&longer, &longer.main), "work0 work3");
    assert_eq!(longer.stops.iter().filter(|s| s.required).count(), 2);
    let equal = synthetic(&[vec![1, 2], vec![3], vec![3]]);
    let mut multi = equal.clone();
    let e = &mut multi.cards[1].edges;
    let target = e.pop().unwrap().targets.remove(0);
    e[0].targets.push(target);
    for (chart, reason) in [
        (equal, Simple::Ambiguous),
        (multi, Simple::MultiTarget),
        (synthetic(&[vec![1], vec![0]]), Simple::NoFinish),
    ] {
        let p = plan(chart);
        assert_eq!(p.simple, Some(reason));
        let layout = p.layout(Metrics::new(880.), &BTreeSet::new());
        assert_eq!(layout.stations.len(), p.stops.len());
        assert!(!layout.captions.is_empty());
        verify(&layout);
    }
}
#[test]
fn crossing_and_wrapped_returns_use_a_named_destination() {
    let p = plan(synthetic(&[
        vec![1],
        vec![2],
        vec![3, 0],
        vec![4, 1],
        vec![5],
    ]));
    for width in [560., 1200.] {
        let l = p.layout(Metrics::new(width), &BTreeSet::new());
        assert!(
            l.captions
                .iter()
                .any(|s| s.text.starts_with("Back to s1") && s.target == Some(1)),
            "{l:?}"
        );
        verify(&l);
    }
}
#[test]
fn limits_and_recorded_returns_survive_completion_without_moving_stops() {
    let mut r = view(saved("builtin/fix-issue"));
    let before = Plan::new(&r, &Description::from_view(&r));
    let loop_id = before
        .loops
        .iter()
        .position(|l| l.info.limit == Some(5))
        .unwrap();
    let c = before
        .connections
        .iter()
        .find(|c| c.retry == Some(loop_id))
        .unwrap();
    let e = &before.decisions[*c.decisions.first().unwrap()];
    assert!(before.loops[loop_id].info.recorded.is_none());
    r.facts.route.taken = vec![
        crate::route::Taken {
            edge: e.edge.unwrap(),
            frame: e.frame.clone(),
            invocation: None,
            attempt: None,
            join: None
        };
        3
    ];
    r.execution_state = RunExecutionState::Succeeded;
    let after = Plan::new(&r, &Description::from_view(&r));
    assert_eq!(after.loops[loop_id].info.recorded, Some(3));
    let layout = |p: &Plan| p.layout(Metrics::new(880.), &BTreeSet::new());
    assert_eq!(layout(&before).stations, layout(&after).stations);
    assert_eq!(layout(&before).tracks, layout(&after).tracks);
    assert!(
        layout(&after)
            .captions
            .iter()
            .any(|c| c.text.contains("3 returns"))
    );
}

fn hundred(dense: bool) -> Diagram {
    let edges = (0..100)
        .map(|i| {
            if dense {
                (0..100).collect()
            } else if i % 10 == 9 {
                vec![i + 1, i - 8]
            } else {
                vec![i + 1]
            }
        })
        .collect::<Vec<_>>();
    synthetic(&edges)
}

#[test]
#[ignore = "release-only timing check"]
fn route_layout_for_a_hundred_states() {
    use std::{hint::black_box, time::Instant};
    for dense in [false, true] {
        let v = view(hundred(dense));
        let d = Description::from_view(&v);
        let mut timings = vec![];
        for _ in 0..16 {
            let start = Instant::now();
            let plan = Plan::new(black_box(&v), black_box(&d));
            let result = plan.layout(Metrics::new(880.), &BTreeSet::new());
            timings.push(start.elapsed());
            assert_eq!(result.simple == Some(Simple::Dense), dense);
            assert_eq!(black_box(result).stations.len(), 100);
        }
        timings.sort();
        eprintln!(
            "100 jobs, dense {dense} · median {:?} · max {:?}",
            timings[8], timings[15]
        );
        assert!(timings[15].as_millis() < 50);
    }
}
#[test]
fn a_prior_choice_and_the_latest_bypass_remain_separate() {
    // Build -> optional approval -> publish -> back to Build.
    let mut r = view(synthetic(&[vec![1, 2], vec![2], vec![0, 3]]));
    let diagram = r.chart.as_ref().unwrap();
    let edge = |u: usize, i: usize| diagram.cards[u + 1].edges[i].index.unwrap();
    let taken = |u, i| crate::route::Taken {
        frame: NodePath::new(),
        invocation: None,
        attempt: None,
        edge: edge(u, i),
        join: None,
    };
    r.steps = [0, 1, 2, 0]
        .into_iter()
        .map(|i| crate::RunStepDetail {
            node_path: format!("s{i}/work{i}").parse().unwrap(),
            status: crate::RunStepStatus::Done,
            ..Default::default()
        })
        .collect();
    let read = |r: &View| Plan::new(r, &Description::from_view(r));
    let unknown = read(&r);
    let optional = unknown.link(0, 1).unwrap();
    assert_eq!(unknown.progress.travel[optional], Travel::Unknown);
    r.facts.route.taken = vec![taken(0, 0), taken(1, 0), taken(2, 0)];
    let earlier = read(&r);
    assert_eq!(earlier.progress.marks[1].state, State::Done);
    assert_eq!(earlier.progress.travel[optional], Travel::Taken);
    r.facts.route.taken.push(taken(0, 1));
    let now = read(&r);
    assert_eq!(now.progress.travel[optional], Travel::Bypassed);
    assert_eq!(now.progress.travel[now.link(0, 2).unwrap()], Travel::Taken);
    assert_eq!(
        now.progress.marks[1],
        Mark {
            state: State::Skipped,
            visits: 1,
            ended_here: false
        }
    );
    assert_eq!(now.progress.marks[0].visits, 2);
    assert_eq!(now.progress.marks[2].state, State::Done);
    assert_eq!(
        now.decisions[now.connections[optional].decisions[0]].occurrences,
        [0]
    );
    assert_eq!(
        earlier.layout(Metrics::new(880.), &BTreeSet::new()),
        now.layout(Metrics::new(880.), &BTreeSet::new())
    );
}

#[test]
fn failure_before_future_work_keeps_the_rest_of_the_track_hollow() {
    let mut r = view(synthetic(&[vec![1], vec![2], vec![3]]));
    r.execution_state = RunExecutionState::Failed;
    r.facts.route.taken.push(crate::route::Taken {
        edge: 0,
        attempt: None,
        invocation: None,
        frame: NodePath::new(),
        join: None,
    });
    r.active_step_index = 1;
    r.steps = vec![crate::RunStepStatus::Done, crate::RunStepStatus::Failed]
        .into_iter()
        .enumerate()
        .map(|(i, status)| crate::RunStepDetail {
            node_path: format!("s{i}/work{i}").parse().unwrap(),
            status,
            ..Default::default()
        })
        .collect();
    let p = Plan::new(&r, &Description::from_view(&r));
    assert_eq!(p.progress.travel[p.link(0, 1).unwrap()], Travel::Taken);
    assert_eq!(p.progress.travel[p.link(1, 2).unwrap()], Travel::Ahead);
    assert!(p.progress.marks[1].ended_here);
    assert_eq!(p.progress.marks[1].state, State::Failed);
    assert_eq!(p.progress.marks.iter().filter(|m| m.ended_here).count(), 1);
}
#[test]
fn implement_feature_has_a_choice_with_a_rejoin_a_correction_and_an_early_end() {
    let p = plan(saved("project/implement-feature"));
    let pos = |id: &str| {
        p.stops
            .iter()
            .position(|s| matches!(&s.key,StepKey::Path(path) if path.id()==Some(id)))
            .unwrap()
    };
    let approve = pos("approve_major");
    let publish = pos("publish");
    let correct = pos("correct_tests");
    let explain = p
        .stops
        .iter()
        .position(|s| s.title == "Explain and cancel the issue")
        .unwrap();
    for width in [560., 880., 1200.] {
        let l = p.layout(Metrics::new(width), &BTreeSet::new());
        let y = |id| l.stations.iter().find(|s| s.id == id).unwrap().circle.y;
        assert!(y(approve) > y(publish));
        assert!(y(correct) > y(pos("green")));
        assert!(y(explain) > y(pos("challenge")));
        for words in [
            "A breaking change needs your approval",
            "Rejoins at Commit",
            "The issue needs no change",
            "End · Cancellation of this issue is confirmed",
        ] {
            assert!(
                l.captions.iter().any(|c| c.text.contains(words)),
                "missing {words} at {width} in {:?}",
                l.captions.iter().map(|c| &c.text).collect::<Vec<_>>()
            );
        }
        assert!(
            l.tracks
                .iter()
                .any(|t| t.source == TrackSource::Edge(p.link(approve, publish).unwrap()))
        );
    }
}

#[test]
fn a_failure_path_with_real_work_keeps_the_explanation_and_its_end() {
    let p = plan(drawn(
        r#"
id: failed
initial: check
states:
  check:
    invoke:
      id: run
      src: bruk.shell
      onDone: {target: done}
      onError: {description: The test could not start, target: explain}
  explain:
    invoke:
      id: explain
      src: bruk.agent
      onDone: {description: The reason was posted, target: failed}
  failed:
    invoke: {id: error, src: bruk.fail}
  done: {type: final}
"#,
    ));
    let l = p.layout(Metrics::new(880.), &BTreeSet::new());
    assert_eq!(keys(&p, &p.main), "run");
    assert_eq!(l.stations.len(), 2);
    assert!(l.stations[1].circle.y > l.stations[0].circle.y);
    assert_eq!(
        l.captions[0].text,
        "Choice at check · The test could not start"
    );
    assert_eq!(
        l.captions[1].text,
        "Ends in failure · The reason was posted"
    );
    verify(&l);
}

mod parallel;
mod snapshots;

#[test]
fn a_saved_loop_badge_does_not_add_unrecorded_jobs_to_an_ordered_map() {
    let first = crate::RunStepDetail {
        title: "Check".into(),
        status: crate::RunStepStatus::Failed,
        node_path: "tests/check".parse().unwrap(),
        loop_badge: Some("Attempt 9 of 10".into()),
        ..Default::default()
    };
    let mut second = first.clone();
    second.status = crate::RunStepStatus::Done;
    let queued = crate::RunStepDetail {
        title: "Future".into(),
        ..Default::default()
    };
    let mut v = View {
        steps: vec![first, second, queued],
        ..Default::default()
    };
    for chart in [None, Some(saved("builtin/fix-issue"))] {
        v.chart = chart;
        let p = Plan::new(&v, &Description::from_view(&v));
        assert_eq!(p.simple, Some(Simple::Recorded));
        assert_eq!(p.stops.len(), 2);
        assert_eq!(p.stops[0].visits, [0]);
        assert_eq!(p.stops[1].visits, [1]);
        assert!(p.loops.is_empty() && p.connections.is_empty());
        assert_eq!(p.progress.marks[0].state, State::Failed);
        assert_eq!(p.progress.marks[1].state, State::Done);
        for width in [97., 180., 450., 1000.] {
            let l = p.part(Metrics::new(width), None);
            assert_eq!(l.stations.len(), 2);
            assert_eq!(l.tracks.len(), 1);
            assert_eq!(l.tracks[0].source, TrackSource::Order);
            assert!(l.captions.is_empty());
        }
    }
}

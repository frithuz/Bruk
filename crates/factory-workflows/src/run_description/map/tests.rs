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

use super::*;
use crate::{
    RunStepDetail, RunStepStatus as Status,
    route::{JoinResult, LaneResult, Taken},
};
use serde_json::json;

fn lanes(n: usize, policy: &str) -> Diagram {
    let mut states = json!({});
    for i in 0..n {
        states[format!("lane{i}")] = json!({"initial":"read","states":{
            "read":{"invoke":{"id":format!("job{i}"),"src":"bruk.agent","onDone":{"target":"finished"}}},
            "finished":{"type":"final"}
        }});
    }
    drawn(&json!({"id":"parallel","initial":"review","states":{
        "review":{"type":"parallel","states":states,"onDone":{
            "actions":[{"type":"bruk.join","params":{"field":"result","policy":policy}}],"target":"after"}},
        "after":{"invoke":{"id":"finalize","src":"bruk.shell","onDone":{"target":"done"}}},
        "done":{"type":"final"}
    }}).to_string())
}
fn join(r: &mut View, statuses: &[&str]) {
    let edge = r
        .chart
        .as_ref()
        .unwrap()
        .cards
        .iter()
        .find(|c| c.title == "review")
        .unwrap()
        .edges[0]
        .index
        .unwrap();
    r.facts.route.taken.push(Taken {
        frame: NodePath::new(),
        edge,
        invocation: None,
        attempt: None,
        join: Some(JoinResult {
            ok: true,
            lanes: statuses
                .iter()
                .enumerate()
                .map(|(i, s)| LaneResult {
                    id: format!("lane{i}"),
                    status: s.to_string(),
                    kept: *s == "ok",
                })
                .collect(),
        }),
    });
}
fn read(r: &View) -> Plan {
    Plan::new(r, &Description::from_view(r))
}

#[test]
fn first_success_keeps_its_cancellation_evidence_across_revisits() {
    let mut r = view(lanes(3, "first"));
    join(&mut r, &["ok", "stopped"]);
    let before = read(&r);
    let group = &before.parallel[0];
    assert_eq!(group.rule(), "After the first success");
    assert!(group.lanes[1].canceled);
    assert!(!group.lanes[2].canceled);
    assert_eq!(group.lanes[2].state, State::Future);
    assert_eq!(
        group.lanes[1].label(),
        "lane1 · Canceled after another lane succeeded"
    );
    r.steps.push(RunStepDetail {
        node_path: "review/lane1/read/job1".parse().unwrap(),
        status: Status::Running,
        ..Default::default()
    });
    let during = read(&r);
    let group = &during.parallel[0];
    assert!(!group.joined);
    assert_eq!(group.lanes[1].state, State::Now);
    assert!(!group.lanes[1].canceled);
    r.steps[0].status = Status::Done;
    join(&mut r, &["stopped", "ok", "failed"]);
    let after = read(&r);
    let group = &after.parallel[0];
    assert_eq!(group.joins, [0, 1]);
    assert_eq!(group.lanes[0].state, State::Stopped);
    assert!(group.lanes[0].canceled);
    assert_eq!(group.lanes[1].state, State::Done);
    assert_eq!(group.lanes[2].state, State::Failed);
    assert_eq!(
        before.layout(Metrics::new(880.), &BTreeSet::new()).stations,
        after.layout(Metrics::new(880.), &BTreeSet::new()).stations
    );
}

#[test]
fn review_lanes_are_independent_and_two_different_returns_stay_visible() {
    let mut r = view(saved("project/implement-feature"));
    let p = read(&r);
    let g = &p.parallel[0];
    assert_eq!(g.rule(), "After all lanes finish");
    assert_eq!(
        keys(&p, &g.jobs().collect::<Vec<_>>()),
        "correctness integration security_data operations"
    );
    for (i, id) in g.jobs().enumerate() {
        let StepKey::Path(path) = &p.stops[id].key else {
            panic!()
        };
        r.steps.push(RunStepDetail {
            node_path: path.clone(),
            status: if i < 2 { Status::Done } else { Status::Running },
            ..Default::default()
        });
    }
    let p = read(&r);
    assert_eq!(
        p.parallel[0].summary(),
        "4 parallel lanes · 2 done · 2 happening now"
    );
    for width in [560., 880., 1200.] {
        let l = p.part(Metrics::new(width), Some("Check it’s ready to merge"));
        assert_eq!(l.groups.len(), 1);
        assert_eq!(
            l.tracks
                .iter()
                .filter(|t| matches!(t.source, TrackSource::Lane { .. }))
                .count(),
            4
        );
        assert!(
            l.captions.iter().any(|c| c.text.contains("limit 1")),
            "{:?}",
            l.captions
        );
        assert!(l.captions.iter().any(|c| c.text.contains("limit 3")));
        assert!(
            l.captions
                .iter()
                .any(|c| c.text.contains("After all lanes"))
        );
        assert_eq!(
            keys(&p, &l.stations.iter().map(|s| s.id).collect::<Vec<_>>()),
            "snapshot correctness integration security_data operations collect assess advice fix_mergeability test_fixes"
        );
        verify(&l);
    }
    assert_eq!(read(&view(saved("project/pr-mergeability"))).simple, None);
}

#[test]
fn seven_lanes_show_counts_and_expand_in_order() {
    let mut r = view(lanes(7, "pick"));
    join(&mut r, &["ok", "ok", "failed", "ok", "ok", "failed", "ok"]);
    let p = read(&r);
    let g = &p.parallel[0];
    assert_eq!(g.rule(), "After one lane is picked");
    assert_eq!(g.summary(), "7 parallel lanes · 5 done · 2 didn’t pass");
    for width in [300., 880.] {
        let m = Metrics::new(width);
        let l = p.part(m, None);
        assert_eq!(l.stations.len(), 1);
        assert!(!l.groups[0].open);
        let expanded = p.part_open(m, None, &BTreeSet::from([g.path.clone()]));
        assert_eq!(
            keys(
                &p,
                &expanded.stations.iter().map(|s| s.id).collect::<Vec<_>>()
            ),
            "job0 job1 job2 job3 job4 job5 job6 finalize"
        );
        verify(&expanded);
    }
}

fn nested() -> Diagram {
    let mut root = drawn(
        r#"
id: combo
initial: choose
states:
  choose:
    invoke:
      id: choose
      src: bruk.gate
      onDone:
        - {description: Both sets of checks are needed, target: pair}
        - {description: No checks are needed, target: finish}
  pair:
    type: parallel
    states:
      left:
        initial: call
        states:
          call:
            invoke: {id: left_check, src: composite/inner, onDone: {target: end}}
          end: {type: final}
      right:
        initial: call
        states:
          call:
            invoke: {id: right_check, src: composite/inner, onDone: {target: end}}
          end: {type: final}
    onDone:
      actions: [{type: bruk.join, params: {field: checks, policy: all}}]
      target: finish
  finish:
    invoke: {id: ship, src: bruk.shell, onDone: {target: done}}
  done: {type: final}
"#,
    );
    root.definitions.insert("inner".into(), lanes(2, "all"));
    for side in ["left", "right"] {
        root.calls.insert(
            format!("pair/{side}/call/{side}_check").parse().unwrap(),
            "inner".into(),
        );
    }
    root
}

#[test]
fn parallel_inside_a_reused_composite_in_an_optional_lane_keeps_all_addresses() {
    let mut r = view(nested());
    for side in ["left", "right"] {
        r.steps.push(RunStepDetail {
            node_path: format!("pair/{side}/call/{side}_check/review/lane0/read/job0")
                .parse()
                .unwrap(),
            status: if side == "left" {
                Status::Done
            } else {
                Status::Running
            },
            ..Default::default()
        });
    }
    let p = read(&r);
    assert_eq!(p.parallel.len(), 3);
    assert_eq!(p.stops.len(), 8);
    assert_eq!(keys(&p, &p.main), "choose ship");
    for width in [280., 560., 880., 1200.] {
        let l = p.layout(Metrics::new(width), &BTreeSet::new());
        assert_eq!(l.groups.len(), 3);
        assert!(l.captions.iter().any(|c| c.text.contains("Both sets")));
        assert_eq!(
            keys(&p, &l.stations.iter().map(|s| s.id).collect::<Vec<_>>()),
            "choose job0 job1 finalize job0 job1 finalize ship"
        );
        let left = &p.stops[l.stations[1].id];
        let right = &p.stops[l.stations[4].id];
        assert_ne!(left.key, right.key);
        assert_eq!(left.visits, [0]);
        assert_eq!(right.visits, [1]);
        verify(&l);
    }
    let chart = r.chart.as_mut().unwrap();
    chart.calls.clear();
    chart.definitions.clear();
    let old = read(&r);
    assert_eq!(old.stops.len(), 4);
    assert_eq!(old.stops[1].visits, [0]);
    assert_eq!(old.stops[2].visits, [1]);
}

//! The machine commits its worker events in batches. Check a live
//! worker's exact position against the saved prefix as soon as it lands.
use super::*;
use factory_runner_api::{RunnerEvent, apply_runner_event_to_view_data, run_view_from_history};
use factory_workflow_runtime::execution::{Visit, VisitResult};
use factory_workflows::{
    RunStepStatus as Status, StepTranscriptEntry as Entry,
    run_description::{Description, VisitId, map::Plan, timeline::Timeline},
};

impl Desktop {
    pub(super) fn evidence(&mut self, phase: &str, view: &View) {
        let db = ProjectDatabase::open(&self.path).unwrap();
        let saved = db.list_all_workflow_runs().unwrap().pop().unwrap();
        let events = db
            .list_run_events(&saved.id)
            .unwrap()
            .into_iter()
            .map(|e| RunnerEvent::from_history_json(&e.event_json).unwrap())
            .collect::<Vec<_>>();
        let journal = db.workflow_journal(1, &saved.id).unwrap().unwrap();
        let p = journal.checkpoint();
        if phase == "restart" {
            let seconds = p.host().elapsed_ms / 1000;
            let elapsed = format!("{}:{:02}", seconds / 60, seconds % 60);
            assert_eq!(saved.duration_ms, p.host().elapsed_ms);
            assert_eq!(view.total_elapsed, elapsed);
            assert!(
                self.app
                    .screen()
                    .matches(&format!("id:run-footer-summary >> text:Elapsed {elapsed}"))
                    .unwrap()
            );
        }
        let frozen = p.frozen();
        assert_eq!(frozen.workflow.canonical_id, "project/implement-feature");
        assert_eq!(frozen.workflow.source, checkout::WORKFLOW);
        assert!(
            frozen
                .composites
                .values()
                .any(|d| d.source == checkout::COMPOSITE)
        );
        let draft = db
            .review_drafts()
            .unwrap()
            .pop()
            .map(|(_, d)| d.general)
            .unwrap_or_default();
        let start = saved.started_at;
        let history = p.state().snapshot.history();
        let d = Description::from_view(view);
        verify(phase, history, view, &d);
        if let Some(work) = history.iter().find(|v| v.work.invoke_id == "approve_major") {
            let id = work.work.gate_id().unwrap();
            let snap = &view.facts.changes.gates[&id];
            assert_eq!(p.host().review_seals[&id], snap.seal());
            assert_eq!(view.facts.changes.gates.len(), 1);
            assert_eq!(
                history
                    .iter()
                    .filter(|v| v.work.invoke_id == "approve_major")
                    .count(),
                1
            );
            let path = self.path.with_file_name("review.json");
            let original = json!({"gate":id,"snapshot":snap,"entries":d.entries.iter().filter_map(|l|match l.get(view)?{
                Entry::ToolCall{..}=>l.get(view)?.id(),_=>None
            }).collect::<Vec<_>>()});
            if phase == "gate" {
                fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
            } else {
                let before: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                assert_eq!(original, before);
            }
            if phase == "stopped" {
                assert!(matches!(work.result, VisitResult::Completed(_)));
                assert!(draft.is_empty());
                assert_eq!(
                    view.facts
                        .route
                        .outcomes
                        .iter()
                        .filter(|o| o.choice.is_some())
                        .count(),
                    1
                );
                let last = history.last().unwrap();
                assert_eq!(last.work.invoke_id, "publish");
                assert!(!matches!(last.result, VisitResult::Completed(_)));
            } else {
                assert!(matches!(work.result, VisitResult::Pending));
                assert_eq!(draft, if phase == "gate" { "" } else { NOTE });
            }
        }
        if let Some(previous) = self.pending.pop() {
            let mut prefix = View::starting(PROJECT, &view.workflow_name, 1);
            let mut found = false;
            for e in &events {
                apply_runner_event_to_view_data(&mut prefix, e);
                if prefix.facts == previous.facts
                    && Description::from_view(&prefix) == Description::from_view(&previous)
                {
                    same(&previous, &prefix, start, "");
                    found = true;
                    break;
                }
            }
            assert!(
                found,
                "lost the previous live worker's events before {phase}"
            );
        }
        if matches!(phase, "repair" | "fix") {
            self.pending.push(view.clone());
        } else {
            let mut replay = run_view_from_history(PROJECT, &view.workflow_name, 1, &events);
            if view.execution_state == State::Interrupted {
                replay.facts.interrupted();
                replay.execution_state = State::Interrupted;
                replay.settle_entries(Status::Failed);
            }
            same(view, &replay, start, &draft);
            if matches!(phase, "paused" | "restart" | "stopped") {
                same(view, &saved.view, start, &draft)
            }
        }
        views::compare(&mut self.app, phase, view, start, &draft);
    }
}

fn same(live: &View, replay: &View, start: i64, draft: &str) {
    let l = Description::from_view(live);
    let r = Description::from_view(replay);
    assert_eq!(live.execution_state, replay.execution_state);
    assert!(live.facts == replay.facts, "run evidence");
    assert!(l == r, "tries, inspector, upcoming work and Activity");
    assert_eq!(l.headline(live), r.headline(replay));
    assert_eq!(
        l.story_with_notes(live, now(), false, |_| draft.to_owned()),
        r.story_with_notes(replay, now(), false, |_| draft.to_owned())
    );
    assert!(Plan::new(live, &l) == Plan::new(replay, &r), "Route map");
    assert_eq!(
        Timeline::new(live, &l, Some(start * 1000), now()),
        Timeline::new(replay, &r, Some(start * 1000), now())
    );
    for record in &l.entries {
        assert!(
            record.get(live) == record.get(replay),
            "Activity {:?}",
            record.key
        )
    }
    for snap in live
        .facts
        .changes
        .gates
        .values()
        .chain(&live.facts.changes.latest)
    {
        assert!(l.change(live, snap) == r.change(replay, snap));
    }
}

fn verify(phase: &str, history: &[Visit], view: &View, d: &Description) {
    assert!(
        !serde_json::to_string(view)
            .unwrap()
            .contains(provider::PRIVATE)
    );
    for t in &view.facts.tries {
        let v = d.visit(&VisitId::Attempt(t.id.clone())).unwrap();
        let step = history.iter().find(|s| s.work.id.attempt == t.id).unwrap();
        assert_eq!(step.work.id.path, t.path);
        assert_eq!(v.ordinal, t.ordinal);
        match &step.result {
            VisitResult::Completed(_) => assert_eq!(v.status, Status::Done),
            VisitResult::Failed(_) => assert_eq!(v.status, Status::Failed),
            VisitResult::Pending => assert_eq!(t.outcome, None),
            VisitResult::Canceled => assert_eq!(v.status, Status::Stopped),
        }
    }
    let count = |name: &str| history.iter().filter(|v| v.work.invoke_id == name).count();
    if phase == "questions" {
        assert_eq!(count("challenge"), 1);
        assert_eq!(d.calls, 1);
        return;
    }
    assert_eq!(count("challenge"), 2);
    assert_eq!(count("refine"), 1);
    assert_eq!(count("green"), 2);
    let notices=d.entries.iter().filter(|l| {
        matches!(l.get(view), Some(Entry::Notice { message, .. }) if message==provider::DIAGNOSTIC)
    });
    assert_eq!(notices.count(), 1);
    let mut calls = std::collections::BTreeSet::new();
    let mut failed = 0;
    for loc in &d.entries {
        let e = loc.get(view).unwrap();
        if let Entry::ToolCall { target, .. } = e {
            let m = e.record().unwrap();
            assert!(calls.insert(m.id));
            let v = &d.visits[loc.visit.unwrap()];
            assert_eq!(v.record(view).unwrap().id, m.attempt);
            if m.exit_code == Some(100) {
                failed += 1;
                assert_eq!(v.label(), "Didn’t pass");
                assert_eq!(v.consequence.exit_code, Some(100));
                assert!(v.consequence.route.as_ref().unwrap().contains("one repair"));
            }
            if target == provider::CHILD {
                assert!(m.parent.is_some());
            }
        }
    }
    assert_eq!(failed, 1);
    assert_eq!(calls.len(), d.calls);
    let rounds = match phase {
        "repair" => 0,
        "fix" => 1,
        _ => 2,
    };
    for id in provider::REVIEWERS {
        assert_eq!(count(id), rounds)
    }
    assert_eq!(count("assess"), rounds);
    if rounds < 2 {
        assert_eq!(view.execution_state, State::Running)
    } else {
        assert_eq!(count("approve_major"), 1)
    }
}

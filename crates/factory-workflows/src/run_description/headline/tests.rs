use super::*;
use crate::{
    BrukCatalog, QuestionRound, RunStepDetail, StepAgentInfo,
    chart::diagram::Diagram,
    output::{Failure, StoragePause},
    route::Taken,
    transcript::EntryId,
};
fn headline(view: &View) -> Headline {
    Description::from_view(view).headline(view)
}
#[test]
fn every_state_has_a_reviewable_headline_and_status_without_inventing_an_outcome() {
    use RunLabel as L;
    use State::*;
    for (state, label, words) in [
        (Running, L::Working, "This run is in progress"),
        (Pausing, L::Working, "This run is pausing"),
        (Paused, L::OnHold, "This run is paused"),
        (Resuming, L::Working, "This run is resuming"),
        (
            WaitingForSetup,
            L::NeedsYou,
            "Your help is needed with setup",
        ),
        (NeedsApproval, L::NeedsYou, "Your review is needed"),
        (
            NeedsSignIn,
            L::NeedsYou,
            "Sign in or check agent setup to continue",
        ),
        (Frozen, L::OnHold, "This run is on hold"),
        (TimedOut, L::OnHold, "On hold — a step timed out"),
        (
            SettingsChanged,
            L::OnHold,
            "On hold — review the changed settings",
        ),
        (
            MergeConflict,
            L::OnHold,
            "On hold — resolve the merge conflict",
        ),
        (Interrupted, L::OnHold, "This run was interrupted"),
        (Succeeded, L::Done, "This run finished"),
        (Failed, L::Unfinished, "This run didn’t finish"),
        (Stopped, L::Stopped, "This run was stopped"),
    ] {
        let line = headline(&View {
            execution_state: state,
            ..Default::default()
        });
        assert_eq!(line.label, label);
        assert_eq!(line.text, words);
    }
}

fn worker(path: &str) -> RunStepDetail {
    RunStepDetail {
        title: "Check the issue".into(),
        node_path: path.parse().unwrap(),
        status: Status::Running,
        step_kind: "agent_task".into(),
        agent: StepAgentInfo {
            provider: "Codex".into(),
            agent_name: "Reviewer".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}
#[test]
fn simultaneous_requests_take_priority_and_survive_pause_without_becoming_work() {
    let mut view = View {
        execution_state: State::Running,
        steps: vec![worker("one/a"), worker("two/b")],
        ..Default::default()
    };
    assert_eq!(headline(&view).text, "2 steps are running at once");
    view.steps[0].question_round = Some(QuestionRound {
        id: "ask".into(),
        questions: vec![
            factory_types::AgentQuestion {
                question: "When?".into(),
                options: vec![]
            };
            2
        ],
    });
    view.steps[0].status = Status::WaitingForAnswers;
    view.facts
        .route
        .requests
        .insert("ask".into(), "one/a".parse().unwrap());
    assert_eq!(headline(&view).text, "Codex has 2 questions for you");
    for n in 0..2 {
        view.steps.push(RunStepDetail {
            node_path: format!("review{n}/gate").parse().unwrap(),
            status: Status::NeedsApproval,
            gate_id: Some(format!("gate{n}")),
            ..Default::default()
        });
    }
    view.facts
        .route
        .requests
        .insert("grant".into(), "two/b".parse().unwrap());
    let line = headline(&view);
    assert_eq!(line.text, "4 requests need your attention");
    assert_eq!(
        line.requests
            .iter()
            .map(|r| r.id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["ask", "gate0", "gate1", "grant"]
    );
    view.execution_state = State::Paused;
    let line = headline(&view);
    assert_eq!(line.label, RunLabel::NeedsYou);
    assert!(line.text.contains("paused"));
    assert_eq!(line.requests.len(), 4);
    view.execution_state = State::Interrupted;
    assert!(headline(&view).requests.is_empty());
    view.execution_state = State::Stopped;
    assert!(headline(&view).requests.is_empty());
}

#[test]
fn silence_sign_in_timeout_and_storage_do_not_share_a_headline() {
    let mut view = View {
        execution_state: State::Running,
        steps: vec![worker("work/job")],
        ..Default::default()
    };
    assert_eq!(headline(&view).text, "Waiting for Codex");
    view.execution_state = State::NeedsSignIn;
    assert_eq!(headline(&view).text, "Codex needs you to sign in");
    view.execution_state = State::TimedOut;
    assert_eq!(headline(&view).text, "On hold — Codex stopped responding");
    view.facts.storage = Some(StoragePause {
        step: 0,
        entry: EntryId::new_v4(),
        reason: Failure::DiskFull,
    });
    view.execution_state = State::Pausing;
    assert!(headline(&view).text.contains("pausing because"));
    view.execution_state = State::Paused;
    assert_eq!(
        headline(&view).text,
        "Bruk paused because it couldn’t save tool output"
    );
    view.execution_state = State::Failed;
    view.steps[0].status = Status::Failed;
    assert_eq!(headline(&view).text, "Stopped at “Check the issue”");
}

#[test]
fn implement_feature_uses_the_recorded_end_and_keeps_a_hold_verdict_separate_from_a_hold() {
    let catalog = BrukCatalog::load_for_project(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    );
    let frozen = catalog.charts.freeze("project/implement-feature").unwrap();
    let diagram = Diagram::frozen(&frozen, &catalog.charts.registry).unwrap();
    let mut view = View {
        chart: Some(diagram.clone()),
        execution_state: State::Succeeded,
        ..Default::default()
    };
    for (state, words) in [
        ("no_change", "Cancellation of this issue is confirmed"),
        ("needs_review", "The result needs human review"),
        ("pr_opened", "The open pull request is verified"),
        ("fix_mergeability", "HOLD"),
    ] {
        let edge = diagram
            .cards
            .iter()
            .flat_map(|c| &c.edges)
            .find(|e| {
                e.targets.iter().any(|p| p.id() == Some(state))
                    && e.note.as_deref().is_some_and(|note| note.contains(words))
            })
            .unwrap();
        view.facts.route.taken.push(Taken {
            frame: NodePath::new(),
            invocation: None,
            edge: edge.index.unwrap(),
            attempt: None,
            join: None,
        });
        if state != "fix_mergeability" {
            assert_eq!(headline(&view).text, format!("Finished — {words}"));
        }
    }
    view.execution_state = State::Running;
    let mut first = worker("fix_mergeability/fix_mergeability");
    first.status = Status::Done;
    view.steps = vec![first, worker("fix_mergeability/fix_mergeability")];
    let line = headline(&view);
    assert_eq!(line.label, RunLabel::Working);
    assert!(line.text.starts_with("Codex is "));
    assert!(line.text.ends_with(", second try"));
}

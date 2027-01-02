use super::*;
use crate::{
    GateAnswer, QuestionRound, RunStepDetail, StepAgentInfo,
    output::{Failure, StoragePause},
    run_facts::{RunFact, pull_request},
    transcript::EntryId,
};

fn story(view: &View) -> Story {
    Description::from_view(view).story(view, 50_000)
}
fn job(title: &str, status: Status) -> RunStepDetail {
    RunStepDetail {
        title: title.into(),
        status,
        node_path: title.parse().unwrap(),
        step_kind: "agent_task".into(),
        agent: StepAgentInfo {
            provider: "Codex".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn parallel_reviews_include_each_choice_and_the_worker_that_can_still_run() {
    let mut r = View {
        execution_state: State::NeedsApproval,
        steps: vec![
            job("Check", Status::NeedsApproval),
            job("Sign", Status::NeedsApproval),
            job("Tests", Status::Running),
        ],
        ..Default::default()
    };
    r.steps[0].gate_id = Some("verify".into());
    r.steps[1].gate_id = Some("confirm".into());
    r.steps[0].gate_choices = [("go", "Publish report"), ("back", "Recheck")]
        .map(|(id, label)| factory_types::GateChoice {
            id: id.into(),
            label: label.into(),
            files: vec![],
        })
        .into();
    let text = story(&r).now;
    assert_eq!(
        text.text(),
        concat!(
            "Your review is needed for “Check”. Publish report — The workflow decides what follows. It may continue or end. ",
            "Recheck — The workflow decides what follows. It may continue or end. Your review is needed for “Sign”. ",
            "Approve — The workflow decides what follows. It may continue or end. Decline — The workflow decides what follows. It may continue or end. Codex is working on “Tests”."
        )
    );
    assert_eq!(text.words.iter().filter(|w| w.link.is_some()).count(), 3);
    r.execution_state = State::Paused;
    r.facts
        .queued_reviews
        .insert("verify".into(), GateAnswer::Approve { note: None });
    assert_eq!(
        story(&r).now.text(),
        concat!(
            "This run is paused. Choose Resume to continue. Your review is needed for “Sign”. ",
            "Approve — The workflow decides what follows. It may continue or end. Decline — The workflow decides what follows. It may continue or end. “Check” — saved for resume."
        )
    );
}
#[test]
fn a_question_names_the_person_asking_and_links_to_the_waiting_try() {
    let mut r = View {
        execution_state: State::Running,
        steps: vec![job("Plan", Status::WaitingForAnswers)],
        ..Default::default()
    };
    r.steps[0].question_round = Some(QuestionRound {
        id: "clarify".into(),
        questions: vec![
            factory_types::AgentQuestion {
                question: "Which?".into(),
                options: vec![]
            };
            2
        ],
    });
    let s = story(&r);
    assert_eq!(s.now.text(), "Codex has 2 questions for you at “Plan”.");
    assert!(s.now.words.iter().any(|w| {
        w.link
            .as_ref()
            .is_some_and(|l| l.target == Target::Try(VisitId::Row(0)))
    }));
}
#[test]
fn holds_name_the_actual_next_action() {
    for (state, reason, expected) in [
        (
            State::Frozen,
            "The agent is disabled",
            "The agent is disabled. Check the hold above for the available ways to continue.",
        ),
        (
            State::NeedsSignIn,
            "Not signed in",
            "Not signed in. Check sign-in and agent setup before continuing.",
        ),
        (
            State::TimedOut,
            "No reply for 15 minutes",
            "No reply for 15 minutes. Use Retry Step to try this step again.",
        ),
        (
            State::SettingsChanged,
            "The agent changed settings",
            "The agent changed settings. Keep or undo the settings changes to continue.",
        ),
        (
            State::MergeConflict,
            "Both lanes changed README",
            "Both lanes changed README. Resolve the conflicting files, then choose Resume.",
        ),
        (
            State::Interrupted,
            "The Mac shut down",
            "The Mac shut down. Use Recover Run to check what happened before continuing.",
        ),
        (
            State::Interrupted,
            "",
            "The run was interrupted. No reason was recorded. Use Recover Run to check what happened before continuing.",
        ),
    ] {
        let s = story(&View {
            execution_state: state,
            subtitle: reason.into(),
            ..Default::default()
        });
        assert_eq!(s.now.text(), expected);
        assert!(!s.ended);
        assert!(s.next.words.is_empty());
    }
    let mut r = View {
        execution_state: State::Paused,
        ..Default::default()
    };
    r.facts.storage = Some(StoragePause {
        step: 2,
        entry: EntryId::new_v4(),
        reason: Failure::DiskFull,
    });
    assert_eq!(
        story(&r).now.text(),
        "Paused for storage. The disk is full. Check step 3. Free space in Settings › Advanced or restore access to storage, then choose Resume. Unsaved output may be lost if you quit."
    );
}
#[test]
fn separate_stop_success_and_failure_and_truncate_only_the_excerpt() {
    let mut r = View {
        execution_state: State::Stopped,
        steps: vec![job("Read", Status::Done), job("Patch", Status::Stopped)],
        active_step_index: 1,
        ..Default::default()
    };
    r.facts.ended_ms = Some(49_999);
    let s = story(&r);
    assert!(s.ended && s.next.words.is_empty());
    assert_eq!(s.ended_ms, Some(49_999));
    assert_eq!(s.past.text(), "Codex finished “Read”. “Patch” stopped.");
    assert_eq!(s.now.text(), "This run was stopped.");
    r.execution_state = State::Failed;
    r.steps[1].status = Status::Failed;
    assert_eq!(
        story(&r).now.text(),
        "The run didn’t finish at “Patch”. No error message was recorded."
    );
    r.steps[1]
        .transcript
        .push(crate::StepTranscriptEntry::Failure {
            record: None,
            message: "No access\nto path\nwith spaces\nat midnight".into(),
        });
    let s = story(&r);
    assert_eq!(
        s.now.text(),
        "The run didn’t finish at “Patch”. No access to path with spaces…"
    );
    assert!(s.next.words.is_empty());
    let d = Description::from_view(&r);
    assert_eq!(
        d.failure_evidence(&r).diagnostic,
        Some(d.entries[0].key.clone())
    );
    r.execution_state = State::Succeeded;
    r.steps[1].status = Status::Done;
    r.steps[1].transcript.clear();
    let old = View {
        execution_state: State::Failed,
        workflow_name: "Build".into(),
        subtitle: "Failed 'Build': Missing checkout".into(),
        ..Default::default()
    };
    assert_eq!(
        story(&old).now.text(),
        "The run didn’t finish. Missing checkout."
    );
    let url = "https://host.example/team/repo/pull/42";
    for _ in 0..2 {
        r.facts
            .apply(&r.steps, &RunFact::PullRequestV1 { url: url.into() });
    }
    assert_eq!(r.facts.pull_requests, [url]);
    assert_eq!(pull_request(url), Some(42));
    assert_eq!(
        story(&r).now.text(),
        "This run finished. The run reported a pull request."
    );
    assert!(story(&r).next.words.is_empty());
    for invalid in [
        "file:///tmp/test",
        "https://me@host/team/repo/pull/2",
        "https://host/team/repo/pull/1?x=2",
        "https://host/team/../pull/42",
        "https://host/team/repo/pull/0",
        "https://host/team/repo/pull/3\nx",
    ] {
        assert_eq!(pull_request(invalid), None);
    }
}

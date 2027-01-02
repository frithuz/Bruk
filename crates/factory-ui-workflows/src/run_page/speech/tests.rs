use super::*;
use factory_workflows::{RunStepDetail, output::Failure, transcript::EntryId};

fn working() -> WorkflowRunViewData {
    WorkflowRunViewData {
        execution_state: State::Running,
        steps: vec![RunStepDetail {
            status: Status::Running,
            node_path: "work/action".parse().unwrap(),
            title: "Write tests".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}
fn read(data: &WorkflowRunViewData) -> Snapshot {
    Snapshot::read("the-run".into(), data, &Description::from_view(data))
}

#[test]
fn replacement_keeps_only_the_newest_progress_and_nothing_after_a_hold() {
    let mut queue = Queue::default();
    let mut data = working();
    queue.observe(read(&data), true);
    assert!(queue.progress.is_none());
    for title in ["Check", "Plan", "Run tests"] {
        data.steps[0].title = title.into();
        queue.observe(read(&data), true);
    }
    assert_eq!(queue.progress.take().unwrap(), "Running “Run tests”");
    for _ in 0..100 {
        queue.observe(read(&data), true);
    }
    assert!(queue.progress.is_none() && queue.urgent.is_empty());
    data.steps[0].status = Status::Done;
    queue.observe(read(&data), true);
    data.execution_state = State::Paused;
    queue.observe(read(&data), true);
    assert!(queue.progress.is_none());
    assert_eq!(queue.take_alert(), "This run is paused");
    data.execution_state = State::Succeeded;
    queue.observe(read(&data), true);
    assert_eq!(queue.progress.as_deref(), Some("This run finished"));
}

#[test]
fn simultaneous_requests_are_distinct_even_with_the_same_label() {
    let mut queue = Queue::default();
    let mut data = working();
    queue.observe(read(&data), true);
    for i in 1..=2 {
        data.steps.push(RunStepDetail {
            title: "Review code".into(),
            status: Status::NeedsApproval,
            gate_id: Some(format!("original-{i}")),
            node_path: format!("gate{i}/review").parse().unwrap(),
            ..Default::default()
        });
        queue.observe(read(&data), true);
    }
    data.steps[0].status = Status::WaitingForAnswers;
    data.execution_state = State::Paused;
    queue.observe(read(&data), true);
    let first = queue.take_alert();
    assert_eq!(first.matches("Review code").count(), 2);
    for part in ["Step 2", "Step 3", "Step 1", "answers", "paused"] {
        assert_eq!(first.matches(part).count(), 1, "{first}");
    }
    data.steps[1].gate_id = Some("next".into());
    queue.observe(read(&data), true);
    assert_eq!(
        queue.take_alert(),
        "Your review is needed. Step 2. Review code"
    );
    assert!(queue.progress.is_none());
}

#[test]
fn storage_and_failure_interrupt_even_if_another_request_is_pending() {
    let mut data = working();
    data.steps[0].status = Status::WaitingForAnswers;
    let mut queue = Queue::default();
    queue.observe(read(&data), true);
    data.facts.storage = Some(StoragePause {
        entry: EntryId::new_v4(),
        step: 0,
        reason: Failure::DiskFull,
    });
    queue.observe(read(&data), true);
    data.execution_state = State::Paused;
    queue.observe(read(&data), true);
    let line = queue.take_alert();
    assert!(line.contains("disk is full") && line.contains("Resume"));
    assert!(!line.contains("answers"));
    assert_eq!(line.matches("Storage pause").count(), 1);
    data.execution_state = State::Failed;
    data.steps[0].status = Status::Failed;
    queue.observe(read(&data), true);
    assert!(queue.take_alert().contains("Write tests"));
    assert!(queue.progress.is_none());
}

#[test]
fn returning_to_the_app_reads_only_new_requests_that_still_apply() {
    let mut data = working();
    let mut queue = Queue::default();
    queue.observe(read(&data), true);
    data.execution_state = State::MergeConflict;
    queue.observe(read(&data), true);
    assert_eq!(queue.urgent.len(), 1);
    queue.observe(read(&data), false);
    data.execution_state = State::NeedsSignIn;
    queue.observe(read(&data), false);
    queue.observe(read(&data), true);
    assert_eq!(
        queue.take_alert(),
        "Sign in or check agent setup to continue"
    );
    queue.observe(read(&data), false);
    queue.observe(read(&data), true);
    assert!(queue.urgent.is_empty() && queue.progress.is_none());
    data.execution_state = State::Running;
    queue.observe(read(&data), true);
    assert!(queue.progress.is_some());
    let mut other = read(&data);
    other.run = "another".into();
    queue.observe(other, true);
    assert!(queue.urgent.is_empty() && queue.progress.is_none());
}

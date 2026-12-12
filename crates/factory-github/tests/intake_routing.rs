use factory_github::{ProjectWorkQueue, WorkQueueStage};
use factory_types::{IntakeRoute, ProjectIntake, ProjectIntakes};

#[test]
fn reordering_intakes_changes_the_winner_without_changing_queue_priority() {
    let queue = ProjectWorkQueue::sample_api_gateway();
    let ready = queue.items_in_stage(WorkQueueStage::ReadyForAgents);
    let key = &ready[1].work_key;
    let issue = queue.known_issue(key).unwrap();
    let triage = ProjectIntake::new("Triage", key.source_id.clone(), key.kind);
    let mut fix = ProjectIntake::new("Fix", key.source_id.clone(), key.kind);
    fix.workflow_name = Some("Fix issue".into());
    let triage_id = triage.id;
    let fix_id = fix.id;
    let mut rows = ProjectIntakes::try_from(vec![triage, fix]).unwrap();

    assert_eq!(
        rows.route(&key.source_id, &issue),
        Some(IntakeRoute::Unassigned {
            intake_id: triage_id
        })
    );
    rows.move_to(fix_id, 0).unwrap();
    assert_eq!(
        rows.route(&key.source_id, &issue),
        Some(IntakeRoute::Assigned {
            intake_id: fix_id,
            workflow_name: "Fix issue",
        })
    );
    assert_eq!(queue.queue_position(key), Some((2, ready.len())));
}

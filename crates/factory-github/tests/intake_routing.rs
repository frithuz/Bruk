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

#[test]
fn removing_intakes_only_clears_the_last_enabled_source_and_kind_pair() {
    use factory_module_api::issues::{Issue, IssueList, PullRequest};
    use factory_types::{ProjectSourceId, WorkKey, WorkKind};
    let mut queue = ProjectWorkQueue::empty("project");
    queue.trusted_authors_only = false;
    let source = ProjectSourceId::new("repo");
    let key = |number| WorkKey::new(source.clone(), WorkKind::Issue, number);
    let other = ProjectSourceId::new("other");
    for (id, kind) in [
        (&other, WorkKind::Issue),
        (&source, WorkKind::PullRequest),
        (&source, WorkKind::Issue),
    ] {
        queue
            .intakes
            .add(ProjectIntake::new(
                format!("{id:?} {kind:?}"),
                id.clone(),
                kind,
            ))
            .unwrap();
        let issues = (1..=6)
            .map(|number| {
                let issue = Issue::new(number, "Work", "");
                if kind == WorkKind::PullRequest {
                    issue.with_pull_request(PullRequest::new(
                        "fix",
                        "main",
                        "abc",
                        false,
                        "refs/pull/1/head",
                    ))
                } else {
                    issue
                }
            })
            .collect();
        queue.apply_issue_list(id, kind, "Tracker", &IssueList::new("repo", issues));
        queue
            .skip_issue(&WorkKey::new(id.clone(), kind, 2))
            .unwrap();
    }
    let primary = ProjectIntake::new("Primary", source.clone(), WorkKind::Issue);
    let mut next = ProjectIntake::new("Next", source.clone(), WorkKind::Issue);
    next.workflow_name = Some("Fix".into());
    let mut rows = ProjectIntakes::try_from(vec![primary.clone(), next.clone()]).unwrap();
    queue.reconcile_intakes(&ProjectIntakes::default(), &rows);
    queue.start_issue(&key(3)).unwrap();
    queue.hold_item_for_setup(&key(4), "Setup");
    queue.work_item_mut(&key(5)).unwrap().stage = WorkQueueStage::NeedsYou;
    queue.work_item_mut(&key(6)).unwrap().stage = WorkQueueStage::DoneThisWeek;
    let protected: Vec<_> = queue
        .items
        .iter()
        .filter(|i| i.work_key != key(1))
        .cloned()
        .collect();
    let previous = rows.clone();
    rows.remove(primary.id).unwrap();
    queue.reconcile_intakes(&previous, &rows);
    let item = queue.work_item(&key(1)).unwrap();
    assert_eq!(item.intake_id, Some(next.id));
    assert_eq!(item.workflow_name, "Fix");
    assert_eq!(queue.unmatched_issues.len(), 3);
    let previous = rows.clone();
    rows.edit(next.id, |row| row.enabled = false).unwrap();
    queue.reconcile_intakes(&previous, &rows);
    assert_eq!(queue.items, protected);
    assert_eq!(queue.unmatched_issues.len(), 2);
    assert!(!queue.unmatched_issues.iter().any(|i| i.work_key == key(2)));
    assert!(queue.snapshot(&key(1)).is_none());
    assert!(queue.snapshot(&key(2)).is_none());
    assert!(queue.snapshot(&key(3)).is_some());
}

#[test]
fn only_shared_filters_can_be_verified_by_a_single_listing() {
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
    use factory_types::{ProjectSourceId, WorkKey, WorkKind};
    let source = ProjectSourceId::new("project");
    let mut queue = ProjectWorkQueue::empty("web");
    queue.trusted_authors_only = false;
    let issue = Issue::new(1, "Item", "");
    let key = WorkKey::new(source.clone(), WorkKind::Issue, 1);
    let mut first = ProjectIntake::new("Backend", source.clone(), WorkKind::Issue);
    let mut second = ProjectIntake::new("Team", source.clone(), WorkKind::Issue);
    let shared = IssueFilterClause::raw("team", "eng", false);
    first.filters = vec![
        shared.clone(),
        IssueFilterClause::raw("area", "backend", false),
    ];
    second.filters.push(shared.clone());
    let second_id = second.id;
    queue.intakes.add(first).unwrap();
    queue.intakes.add(second).unwrap();
    assert_eq!(queue.intakes.listing_filters(&source, key.kind), [shared]);
    let list = IssueList::new("project", vec![issue]);
    queue.apply_issue_list(&source, key.kind, "Tracker", &list);
    assert!(queue.work_item(&key).is_none());
    queue.apply_issue_list(
        &source,
        key.kind,
        "Tracker",
        &list.with_server_filtered(true),
    );
    assert_eq!(queue.work_item(&key).unwrap().intake_id, Some(second_id));
}

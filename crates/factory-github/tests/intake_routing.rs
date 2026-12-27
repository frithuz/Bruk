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
                let issue = Issue::new(number, "Work", "").with_author_trusted(true);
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
    queue.work_item_mut(&key(6)).unwrap().stage = WorkQueueStage::Done;
    let mut protected: Vec<_> = queue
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
    // The linked run stays intact. Only its comparison baseline changes.
    let running = protected.iter_mut().find(|i| i.work_key == key(3)).unwrap();
    let routing = running.run_routing.as_mut().unwrap();
    assert_eq!(routing.observed_intake_id, Some(primary.id));
    routing.observed_intake_id = None;
    assert_eq!(queue.items, protected);
    assert_eq!(queue.unmatched_issues.len(), 2);
    assert!(!queue.unmatched_issues.iter().any(|i| i.work_key == key(2)));
    assert!(queue.snapshot(&key(1)).is_none());
    assert!(queue.snapshot(&key(2)).is_none());
    assert!(queue.snapshot(&key(3)).is_some());
}

#[test]
fn complete_base_keeps_unmatched_and_verifies_each_remote_intake_in_order() {
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
    use factory_types::{ProjectSourceId, WorkKey, WorkKind, intake::IntakeListing};
    let source = ProjectSourceId::new("project");
    let mut queue = ProjectWorkQueue::empty("web");
    let mut make = |name, clause| {
        let mut row = ProjectIntake::new(name, source.clone(), WorkKind::Issue);
        row.filters.push(clause);
        queue.intakes.add(row.clone()).unwrap();
        row
    };
    let local = make("Bugs", IssueFilterClause::label("bug"));
    let backend = make("Backend", IssueFilterClause::raw("area", "backend", false));
    let team = make("Team", IssueFilterClause::raw("team", "eng", false));
    let rows = [local.clone(), backend.clone(), team.clone()];
    let mut calls = Vec::new();
    let listing = IntakeListing::read(&rows, |filters| {
        calls.push(filters.to_vec());
        let numbers = match calls.len() {
            1 => vec![1, 2, 3, 4],
            2 => vec![1, 2],
            3 => vec![2, 3],
            _ => panic!("unexpected query"),
        };
        Ok(IssueList::new(
            "project",
            numbers
                .into_iter()
                .map(|n| {
                    let issue = Issue::new(n, "Item", "").with_author_trusted(true);
                    if n == 1 {
                        issue.with_label("bug")
                    } else {
                        issue
                    }
                })
                .collect(),
        )
        .with_server_filtered(true))
    })
    .unwrap();
    assert_eq!(calls, [vec![], backend.filters, team.filters]);
    let diff = queue.apply_intake_listing(&source, WorkKind::Issue, "Tracker", &listing);
    assert_eq!((diff.total_open, diff.unmatched_count), (4, 1));
    for (number, id) in [(1, local.id), (2, backend.id), (3, team.id)] {
        let key = WorkKey::new(source.clone(), WorkKind::Issue, number);
        assert_eq!(queue.work_item(&key).unwrap().intake_id, Some(id));
    }
    assert_eq!(queue.unmatched_issues[0].work_key.number, 4);
}

#[test]
fn partial_base_queries_standard_filters_and_merges_hits_once() {
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
    use factory_types::{ProjectSourceId, WorkKind, intake::IntakeListing};
    let source = ProjectSourceId::new("project");
    let mut row = ProjectIntake::new("Bugs", source.clone(), WorkKind::Issue);
    row.filters.push(IssueFilterClause::label("bug"));
    let listing = IntakeListing::read(std::slice::from_ref(&row), |filters| {
        let bug = |n| {
            Issue::new(n, "Item", "")
                .with_author_trusted(true)
                .with_label("bug")
        };
        if filters.is_empty() {
            return Ok(IssueList::new("project", vec![bug(1)]).with_complete(false));
        }
        assert_eq!(filters, row.filters);
        Ok(IssueList::new("project", vec![bug(1), bug(2)]).with_server_filtered(true))
    })
    .unwrap();
    assert!(!listing.list.complete);
    let mut queue = ProjectWorkQueue::empty("web");
    queue.intakes.add(row).unwrap();
    let diff = queue.apply_intake_listing(&source, WorkKind::Issue, "Tracker", &listing);
    assert_eq!((diff.total_open, diff.ready_count), (2, 2));
}

#[test]
fn run_keeps_its_intake_and_open_winner_through_sync_and_reload() {
    use factory_github::{QueueRunOutcome, work_queue::RunRouting};
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
    use factory_types::{ProjectSourceId, WorkKey, WorkKind, intake::IntakeListing};

    let source = ProjectSourceId::new("project");
    let kind = WorkKind::Issue;
    let key = |n| WorkKey::new(source.clone(), kind, n);
    let mut remote = ProjectIntake::new("Team", source.clone(), kind);
    remote
        .filters
        .push(IssueFilterClause::raw("team", "eng", false));
    remote.workflow_name = Some("Fix".into());
    let mut queue = ProjectWorkQueue::empty("web");
    queue.intakes.add(remote.clone()).unwrap();
    let sync = |queue: &mut ProjectWorkQueue, hits: &[u32]| {
        let listing = IntakeListing::read(std::slice::from_ref(&remote), |filters| {
            let numbers = if filters.is_empty() {
                &[1, 2, 3][..]
            } else {
                hits
            };
            Ok(IssueList::new(
                "project",
                numbers
                    .iter()
                    .map(|&n| Issue::new(n, "Work", "").with_author_trusted(true))
                    .collect(),
            )
            .with_server_filtered(true))
        })
        .unwrap();
        queue.apply_intake_listing(&source, kind, "Tracker", &listing);
    };

    sync(&mut queue, &[1]);
    for n in [2, 3] {
        queue.queue_unmatched_issue(&key(n)).unwrap();
        queue.reassign_workflow(&key(n), "Manual").unwrap();
    }
    // A remote match appears while #2 is waiting. Its manual assignment stands.
    sync(&mut queue, &[1, 2]);
    queue = reload(queue);
    let runs = [1, 2, 3].map(|n| queue.start_issue(&key(n)).unwrap());
    sync(&mut queue, &[3]);
    queue = reload(queue);
    for (n, run) in (1..=3).zip(runs) {
        assert!(queue.finish_item_run(&key(n), run, QueueRunOutcome::Succeeded));
    }
    queue = reload(queue);
    // Only #3 gained a new winner during the run, even though the provider
    // exposes no team field in the snapshot.
    let handed_off = queue.work_item(&key(3)).unwrap();
    assert_eq!(handed_off.stage, WorkQueueStage::ReadyForAgents);
    assert_eq!(handed_off.intake_id, Some(remote.id));
    assert_eq!(handed_off.workflow_name, "Fix");
    assert!(queue.automatic_start_allowed(handed_off));
    for n in 1..=2 {
        assert_eq!(
            queue.work_item(&key(n)).unwrap().run_routing,
            Some(RunRouting {
                intake_id: (n == 1).then_some(remote.id),
                observed_intake_id: Some(remote.id),
            })
        );
    }
    sync(&mut queue, &[1, 2]);
    for n in 1..=2 {
        assert_eq!(
            queue.work_item(&key(n)).unwrap().stage,
            WorkQueueStage::WorkedOn
        );
    }
    // The handoff cleared the manual override. #3 now follows ordinary intake.
    assert!(queue.work_item(&key(3)).is_none());
}

fn reload(queue: ProjectWorkQueue) -> ProjectWorkQueue {
    let mut loaded: ProjectWorkQueue =
        serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
    loaded.intakes = queue.intakes;
    loaded
}

#[test]
fn settings_edits_rebase_open_work_without_replacing_the_run() {
    use factory_github::{QueueRunOutcome, work_queue::RunRouting};
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
    use factory_types::{ProjectSourceId, WorkKey, WorkKind, intake::IntakeListing};

    let source = ProjectSourceId::new("repo");
    let kind = WorkKind::Issue;
    let key = WorkKey::new(source.clone(), kind, 1);
    let mut queue = ProjectWorkQueue::empty("web");
    let mut first = ProjectIntake::new("First", source.clone(), kind);
    first.workflow_name = Some("Fix".into());
    let original = first.id;
    queue.intakes.add(first).unwrap();
    let sync = |queue: &mut ProjectWorkQueue, title: &str| {
        let rows: Vec<_> = queue
            .intakes
            .iter()
            .filter(|row| row.enabled)
            .cloned()
            .collect();
        let listing = IntakeListing::read(&rows, |_| {
            Ok(IssueList::new(
                "repo",
                vec![Issue::new(1, title, "").with_author_trusted(true)],
            )
            .with_server_filtered(true))
        })
        .unwrap();
        queue
            .apply_intake_listing(&source, kind, "Tracker", &listing)
            .newly_queued
    };
    assert_eq!(sync(&mut queue, "Initial"), std::slice::from_ref(&key));
    let run = queue.start_issue(&key).unwrap();
    assert!(queue.finish_item_run(&key, run, QueueRunOutcome::Succeeded));
    let check = |queue: &ProjectWorkQueue, expected| {
        let item = queue.work_item(&key).unwrap();
        assert_eq!(item.stage, WorkQueueStage::WorkedOn);
        assert_eq!(item.run_number, Some(run));
        assert_eq!(item.workflow_name, "Fix");
        assert_eq!(
            item.run_routing,
            Some(RunRouting {
                intake_id: Some(original),
                observed_intake_id: expected
            })
        );
    };
    let mut rows = queue.intakes.clone();
    let apply = |mut queue: ProjectWorkQueue, rows: &ProjectIntakes, expected, title| {
        queue.reconcile_intakes(&queue.intakes.clone(), rows);
        check(&queue, expected);
        let mut queue = reload(queue);
        assert!(sync(&mut queue, title).is_empty());
        check(&queue, expected);
        queue
    };
    rows.edit(original, |row| {
        row.filters.push(IssueFilterClause::label("bug"))
    })
    .unwrap();
    queue = apply(queue, &rows, None, "Title after edit");
    let second = ProjectIntake::new("Second", source.clone(), kind);
    let fallback = second.id;
    rows.add(second).unwrap();
    queue = apply(queue, &rows, Some(fallback), "Title after add");
    rows.edit(fallback, |row| row.name = "Fallback".into())
        .unwrap();
    queue = apply(queue, &rows, Some(fallback), "Title after rename");
    rows.edit(original, |row| row.filters.clear()).unwrap();
    queue = apply(queue, &rows, Some(original), "Title after filter removal");
    rows.move_to(fallback, 0).unwrap();
    queue = apply(queue, &rows, Some(fallback), "Title after reorder");
    rows.edit(fallback, |row| row.enabled = false).unwrap();
    queue = apply(queue, &rows, Some(original), "Title after disable");

    // Only the provider knows whether this higher-priority intake wins.
    rows.edit(fallback, |row| {
        row.enabled = true;
        row.filters
            .push(IssueFilterClause::raw("team", "eng", false));
    })
    .unwrap();
    queue.reconcile_intakes(&queue.intakes.clone(), &rows);
    queue = reload(queue);
    assert!(sync(&mut queue, "Provider verified").is_empty());
    check(&queue, Some(fallback));
    queue = reload(queue);
    assert!(sync(&mut queue, "Another title change").is_empty());
    check(&queue, Some(fallback));
}

#[test]
fn open_pulls_move_between_review_and_fixes_only_when_a_different_intake_wins() {
    use factory_github::QueueRunOutcome;
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList, PullRequest};
    use factory_types::{ProjectSourceId, WorkKey, WorkKind, intake::IntakeListing};

    let source = ProjectSourceId::new("repo");
    let kind = WorkKind::PullRequest;
    let key = WorkKey::new(source.clone(), kind, 1);
    let mut queue = ProjectWorkQueue::empty("web");
    let [review, fixes] = ["Review", "Fixes"].map(|name| {
        let mut row = ProjectIntake::new(name, source.clone(), kind);
        row.workflow_name = Some(name.into());
        row.filters.push(IssueFilterClause::label(name));
        row.filters
            .push(IssueFilterClause::raw("draft", "false", false));
        queue.intakes.add(row.clone()).unwrap();
        row
    });
    let rows = [review.clone(), fixes.clone()];
    let sync = |queue: &mut ProjectWorkQueue, label: &str, sha: &str, draft: bool, trusted| {
        let pull = Issue::new(1, "Pull", "")
            .with_author_trusted(trusted)
            .with_label(label)
            .with_pull_request(PullRequest::new(
                "fix",
                "main",
                sha,
                draft,
                "refs/pull/1/head",
            ));
        let listing = IntakeListing::read(&rows, |filters| {
            let hit = filters.is_empty() || (!draft && filters[0].value == label);
            Ok(
                IssueList::new("repo", hit.then(|| pull.clone()).into_iter().collect())
                    .with_server_filtered(true),
            )
        })
        .unwrap();
        queue
            .apply_intake_listing(&source, kind, "Tracker", &listing)
            .newly_queued
    };
    sync(&mut queue, "Review", "abc", false, true);
    for outcome in [QueueRunOutcome::Succeeded, QueueRunOutcome::Failed] {
        let run = queue.start_issue(&key).unwrap();
        assert!(queue.finish_item_run(&key, run, outcome));
        for (label, draft, trusted) in [
            ("Review", false, true),
            ("Other", false, true),
            ("Fixes", true, true),
            ("Fixes", false, false),
            ("Review", false, true),
        ] {
            assert!(sync(&mut queue, label, "def", draft, trusted).is_empty());
            let item = queue.work_item(&key).unwrap();
            assert_eq!(item.stage, WorkQueueStage::WorkedOn);
            assert_eq!(item.run_number, Some(run));
            assert_eq!(item.run_outcome, Some(outcome));
        }
        assert_eq!(
            sync(&mut queue, "Fixes", "def", false, true),
            std::slice::from_ref(&key)
        );
        let item = queue.work_item(&key).unwrap();
        assert_eq!(item.intake_id, Some(fixes.id));
        assert_eq!(item.workflow_name, "Fixes");
        assert!(queue.automatic_start_allowed(item));
        assert_eq!(item.run_number, None);
        assert_eq!(item.run_outcome, None);
        assert_eq!(item.run_routing, None);
        assert_eq!(item.agent_provider, None);
        assert!(sync(&mut queue, "Fixes", "def", false, true).is_empty());

        // The fixes workflow restores the review label before the run ends.
        let run = queue.start_issue(&key).unwrap();
        assert!(sync(&mut queue, "Review", "ghi", false, true).is_empty());
        assert_eq!(queue.work_item(&key).unwrap().intake_id, Some(fixes.id));
        queue = reload(queue);
        assert!(queue.finish_item_run(&key, run, outcome));
        let item = queue.work_item(&key).unwrap();
        assert_eq!(item.intake_id, Some(review.id));
        assert_eq!(item.workflow_name, "Review");
        assert!(queue.automatic_start_allowed(item));
        assert_eq!(queue.items.len(), 1);
    }
}

#[test]
fn edited_filters_cannot_replay_the_original_intake_but_allow_a_new_unassigned_winner() {
    use factory_github::QueueRunOutcome;
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
    use factory_types::{ProjectSourceId, WorkKey, WorkKind};

    let source = ProjectSourceId::new("repo");
    let kind = WorkKind::Issue;
    let key = WorkKey::new(source.clone(), kind, 1);
    let mut queue = ProjectWorkQueue::empty("web");
    let mut first = ProjectIntake::new("First", source.clone(), kind);
    first.workflow_name = Some("Fix".into());
    let first_id = first.id;
    queue.intakes.add(first).unwrap();
    let sync = |queue: &mut ProjectWorkQueue, label: &str| {
        let issue = Issue::new(1, "Work", "")
            .with_author_trusted(true)
            .with_label(label);
        queue
            .apply_issue_list(
                &source,
                kind,
                "Tracker",
                &IssueList::new("repo", vec![issue]),
            )
            .newly_queued
    };
    sync(&mut queue, "initial");
    let run = queue.start_issue(&key).unwrap();
    assert!(queue.finish_item_run(&key, run, QueueRunOutcome::Failed));

    let mut rows = queue.intakes.clone();
    rows.edit(first_id, |row| {
        row.filters.push(IssueFilterClause::label("bug"))
    })
    .unwrap();
    let mut second = ProjectIntake::new("Second", source.clone(), kind);
    second.filters.push(IssueFilterClause::label("docs"));
    rows.add(second.clone()).unwrap();
    queue.reconcile_intakes(&queue.intakes.clone(), &rows);
    let mut queue = reload(queue);
    assert!(sync(&mut queue, "bug").is_empty());
    assert_eq!(queue.work_item(&key).unwrap().run_number, Some(run));
    assert_eq!(sync(&mut queue, "docs"), std::slice::from_ref(&key));
    let item = queue.work_item(&key).unwrap();
    assert_eq!(item.intake_id, Some(second.id));
    assert_eq!(item.stage, WorkQueueStage::ReadyForAgents);
    assert_eq!(item.workflow_name, "Unassigned");
    assert!(!queue.automatic_start_allowed(item));
}

#[test]
fn preview_routes_unique_matches_at_the_edited_position_without_recording_them() {
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
    use factory_types::{ProjectSourceId, WorkKind};

    let source = ProjectSourceId::new("repo");
    let row = |name| ProjectIntake::new(name, source.clone(), WorkKind::Issue);
    let mut earlier = row("Earlier");
    earlier
        .filters
        .push(IssueFilterClause::raw("area", "backend", false));
    let mut disabled = row("Disabled");
    disabled.enabled = false;
    let draft = row("Draft");
    let mut later = row("Later");
    later
        .filters
        .push(IssueFilterClause::raw("area", "frontend", false));
    let mut queue = ProjectWorkQueue::empty("project");
    queue.intakes =
        ProjectIntakes::try_from(vec![earlier.clone(), disabled, draft.clone(), later]).unwrap();
    let team = IssueFilterClause::raw("team", "eng", false);
    queue
        .intakes
        .edit(draft.id, |row| row.filters.push(team.clone()))
        .unwrap();
    let before = queue.clone();
    let preview = queue
        .preview_intake(
            draft.id,
            |filters| {
                let end = if filters.is_empty() {
                    60
                } else if filters == earlier.filters {
                    35
                } else {
                    assert_eq!(filters, std::slice::from_ref(&team));
                    50
                };
                let issues = (1..=end)
                    .chain([1, end])
                    .map(|n| {
                        Issue::new(n, format!("Task {n}"), "")
                            .with_key(format!("ENG-{n}"))
                            .with_author_trusted(true)
                    })
                    .collect();
                Ok(IssueList::new("repo", issues).with_server_filtered(true))
            },
            |_| panic!("no known work"),
        )
        .unwrap();
    assert!(preview.complete);
    assert_eq!((preview.matching, preview.eligible), (50, 15));
    assert_eq!(
        preview
            .examples
            .iter()
            .map(|e| (e.identifier.as_str(), e.title.as_str()))
            .collect::<Vec<_>>(),
        [
            ("ENG-36", "Task 36"),
            ("ENG-37", "Task 37"),
            ("ENG-38", "Task 38")
        ]
    );
    assert_eq!(queue, before);
}

#[test]
fn preview_separates_filter_hits_from_trust_and_completion_and_reports_partial_reads() {
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList, PullRequest};
    use factory_types::{ProjectSourceId, WorkKind};

    let source = ProjectSourceId::new("repo");
    let mut queue = ProjectWorkQueue::empty("project");
    let mut draft = ProjectIntake::new("Draft", source.clone(), WorkKind::Issue);
    draft.filters.push(IssueFilterClause::label("bug"));
    draft.accept_done = true;
    let id = draft.id;
    queue.intakes.add(draft).unwrap();
    let bug = |n| {
        Issue::new(n, "Bug", "")
            .with_label("bug")
            .with_author_trusted(true)
    };
    let fetch = |_: &[IssueFilterClause]| {
        Ok(IssueList::new(
            "repo",
            vec![
                bug(1).with_author_trusted(false),
                bug(2).with_completed_at("2001-01-01T00:00:00Z"),
                bug(3).with_pull_request(PullRequest::new(
                    "fix",
                    "main",
                    "abc",
                    false,
                    "refs/pull/3/head",
                )),
                Issue::new(4, "Feature", "").with_author_trusted(true),
            ],
        )
        .with_complete(false))
    };
    let preview = queue.preview_intake(id, fetch, |_| Ok(None)).unwrap();
    assert!(!preview.complete);
    assert_eq!((preview.matching, preview.eligible), (2, 0));
    assert!(preview.examples.is_empty());

    queue
        .intakes
        .edit(id, |row| row.include_already_completed = true)
        .unwrap();
    let preview = queue.preview_intake(id, fetch, |_| Ok(None)).unwrap();
    assert_eq!(preview.eligible, 1);
    assert_eq!(preview.examples[0].identifier, "#2");
    queue.apply_issue_list(
        &source,
        WorkKind::Issue,
        "Tracker",
        &IssueList::new("repo", vec![bug(5)]),
    );
    let error = queue
        .preview_intake(id, fetch, |target| {
            assert_eq!(target.number, 5);
            Err("Lookup failed".to_owned())
        })
        .unwrap_err();
    assert_eq!(error, "Lookup failed");
}

#[test]
fn preview_counts_closed_work_no_intake_accepts_from_snapshots_without_lookups() {
    use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
    use factory_types::{ProjectSourceId, WorkKey, WorkKind};

    let source = ProjectSourceId::new("repo");
    let kind = WorkKind::Issue;
    let row = |name, label| {
        let mut row = ProjectIntake::new(name, source.clone(), kind);
        row.filters.push(IssueFilterClause::label(label));
        row
    };
    let accepting = |mut row: ProjectIntake| {
        row.accept_done = true;
        row.include_already_completed = true;
        row
    };
    let bug = |n| {
        Issue::new(n, "Bug", "")
            .with_label("bug")
            .with_author_trusted(true)
    };
    let done = |n| bug(n).with_completed_at("2024-01-01T00:00:00Z");
    let saved = row("Saved", "bug");
    let mut queue = ProjectWorkQueue::empty("project");
    queue.intakes.add(saved.clone()).unwrap();
    let sync = |queue: &mut ProjectWorkQueue, issues| {
        queue.apply_issue_list(&source, kind, "Tracker", &IssueList::new("repo", issues));
    };
    // #1–#30 are closed, #31 is open, and #32 closed while its run goes on.
    sync(&mut queue, (1..=32).map(bug).collect());
    let running = WorkKey::new(source.clone(), kind, 32);
    queue.start_issue(&running).unwrap();
    let mut issues: Vec<_> = (1..=30).chain([32]).map(done).collect();
    issues.push(bug(31));
    sync(&mut queue, issues);
    assert_eq!(
        queue.work_item(&running).unwrap().stage,
        WorkQueueStage::InProgress
    );

    let draft = row("Draft", "bug");
    let mut disabled = accepting(row("Disabled", "bug"));
    disabled.enabled = false;
    let mut pulls = accepting(row("Pulls", "bug"));
    pulls.kind = WorkKind::PullRequest;
    // The numbers looked up, what matched and what the draft would take.
    let preview = |rows: Vec<ProjectIntake>, complete| {
        let mut queue = queue.clone();
        queue.intakes = ProjectIntakes::try_from(rows).unwrap();
        let before = queue.clone();
        let mut calls = Vec::new();
        let preview = queue
            .preview_intake(
                draft.id,
                |_| Ok(IssueList::new("repo", vec![]).with_complete(complete)),
                |target| {
                    calls.push(target.number);
                    Ok(queue
                        .snapshot(&WorkKey::new(source.clone(), target.kind, target.number))
                        .cloned())
                },
            )
            .unwrap();
        assert_eq!(queue, before);
        calls.sort_unstable();
        (calls, preview.matching, preview.eligible)
    };
    let everything: Vec<u32> = (1..=32).collect();
    for complete in [true, false] {
        // Only open work and the running card need a fresh answer. The rest still matches.
        assert_eq!(
            preview(
                vec![
                    draft.clone(),
                    saved.clone(),
                    disabled.clone(),
                    pulls.clone()
                ],
                complete
            ),
            (vec![31, 32], 32, 1),
            "complete={complete}"
        );
        // The unsaved intake counts among the enabled ones.
        assert_eq!(
            preview(vec![accepting(draft.clone()), saved.clone()], complete),
            (everything.clone(), 32, 32)
        );
        // It does even when it's saved turned off, and takes what it would once turned on.
        let off = |mut row: ProjectIntake| {
            row.enabled = false;
            row
        };
        assert_eq!(
            preview(vec![off(draft.clone()), saved.clone()], complete),
            (vec![31, 32], 32, 1)
        );
        assert_eq!(
            preview(vec![off(accepting(draft.clone())), saved.clone()], complete),
            (everything.clone(), 32, 32)
        );
        // The intakes above it still take theirs first.
        assert_eq!(
            preview(vec![saved.clone(), off(draft.clone())], complete),
            (vec![31, 32], 32, 0)
        );
        // An enabled one further down can repeat completions too.
        assert_eq!(
            preview(
                vec![draft.clone(), accepting(row("Later", "bug"))],
                complete
            ),
            (everything.clone(), 32, 1)
        );
    }
}

#[test]
fn preview_looks_up_closed_work_that_a_new_done_choice_opens_or_repeats() {
    use factory_module_api::issues::{Issue, IssueList, TrackerState};
    use factory_types::{ProjectSourceId, WorkKind};

    let source = ProjectSourceId::new("repo");
    let kind = WorkKind::Issue;
    let issue = |n, state: &str| {
        Issue::new(n, "Bug", "")
            .with_author_trusted(true)
            .with_tracker_state(TrackerState::new(state, state, state == "closed"))
    };
    let choose = |queue: &mut ProjectWorkQueue, state: &str| {
        let rules = queue.source_rules.entry(source.clone()).or_default();
        rules
            .completion_states
            .insert(kind, [state.to_owned()].into());
    };
    // #1 and #2 are in review and #3 is closed. Then the choice changes, and the tracker closes #1.
    let preview = |before, after, accepts_done| {
        let mut queue = ProjectWorkQueue::empty("project");
        let mut draft = ProjectIntake::new("Draft", source.clone(), kind);
        draft.accept_done = accepts_done;
        draft.include_already_completed = accepts_done;
        let id = draft.id;
        queue
            .intakes
            .add(ProjectIntake::new("Saved", source.clone(), kind))
            .unwrap();
        choose(&mut queue, before);
        let issues = vec![issue(1, "review"), issue(2, "review"), issue(3, "closed")];
        queue.apply_issue_list(&source, kind, "Tracker", &IssueList::new("repo", issues));
        queue.intakes = ProjectIntakes::try_from(vec![draft]).unwrap();
        choose(&mut queue, after);
        let mut calls = Vec::new();
        let preview = queue
            .preview_intake(
                id,
                |_| Ok(IssueList::new("repo", vec![])),
                |target| {
                    calls.push(target.number);
                    let state = if target.number == 2 {
                        "review"
                    } else {
                        "closed"
                    };
                    Ok(Some(issue(target.number, state)))
                },
            )
            .unwrap();
        (calls, preview.matching, preview.eligible)
    };
    // In Review stops counting as done, so #1 and #2 look open until they're read again.
    assert_eq!(preview("review", "closed", false), (vec![1, 2], 3, 1));
    // Closed starts to count as done, so an intake that repeats completions could take #3.
    assert_eq!(preview("review", "closed", true), (vec![1, 2, 3], 3, 3));
}

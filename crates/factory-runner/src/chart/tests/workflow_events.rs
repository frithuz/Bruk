//! Real runner boundaries, including the first durable freeze.
use super::*;
use factory_modules::{ModuleHost, ModuleHostConfig, ModuleHostSlot};
use factory_workflows::events::{Attribute, OccurrenceKind};

const GATE: &str = r#"
id: test
meta:
  bruk:
    telemetry:
      schema_version: 1
      steps: {review/ask: document.signoff}
      events:
        document.reviewed:
          fields:
            answer: {type: category, values: [approve, request_changes]}
            work_unit: {type: reference}
initial: review
states:
  review:
    meta:
      bruk:
        on_completion:
          ask:
            document.reviewed: {answer: "{{ event.output.choice }}", work_unit: private_doc}
    invoke:
      id: ask
      src: bruk.gate
      onDone: {target: done}
  done: {type: final}
"#;

#[test]
fn logs_only_concurrent_runs_bind_answers_in_reverse_order() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(ModuleHostConfig::new(dir.path()), vec![]));
    let logs = host.telemetry.record_workflow("workflow");
    let mut pending = Vec::new();
    for run in ["first", "second"] {
        let path = dir.path().join(run);
        fs::create_dir(&path).unwrap();
        let store = Arc::new(Memory::default());
        let (mut request, launch) = launch_for(&path, GATE, &store);
        request.agent_modules = AgentModules::new(ModuleHostSlot::running(host.clone()), []);
        request.run_id = run.into();
        let (control, rx) = spawn(request, launch);
        let gate = loop {
            if let RunnerEvent::ApprovalRequested { gate_id, .. } =
                rx.recv_timeout(Duration::from_secs(5)).unwrap()
            {
                break gate_id;
            }
        };
        pending.push((run, store, control, rx, gate));
    }
    assert_eq!(logs.records().len(), 2);
    let mut units = vec![];
    for (run, store, control, rx, gate) in pending.into_iter().rev() {
        let answer = if run == "second" {
            GateDecision::RequestChanges {
                note: Some("private_note".into()),
            }
        } else {
            GateDecision::Approve { note: None }
        };
        assert!(control.resolve_gate(&gate, answer));
        assert!(matches!(
            rx.into_iter().last(),
            Some(RunnerEvent::RunFinished {
                status: RunExecutionState::Succeeded,
                ..
            })
        ));
        let records = logs.records();
        let record = records.last().unwrap();
        let journal = store.0.lock().unwrap().last().unwrap().clone();
        let saved = journal.checkpoint().host();
        assert!(saved.trace.is_none());
        assert!(records.iter().all(|r| r.trace.is_none()));
        assert_eq!(record.run_id, host.telemetry.opaque("run", run));
        assert_eq!(
            records.iter().filter(|r| r.run_id == record.run_id).count(),
            2
        );
        let Data::Event(event) = &record.data else {
            panic!()
        };
        assert_eq!(
            event.execution.step_execution_id,
            Some(host.telemetry.step_execution_id(&saved.rows[&0].attempt))
        );
        assert_eq!(
            event.execution.gate_id,
            Some(host.telemetry.opaque("gate", &gate))
        );
        assert_eq!(
            event.execution.outcome,
            Some(if run == "second" {
                End::Denied
            } else {
                End::Success
            })
        );
        assert_eq!(
            event.fields["answer"],
            Attribute::Category(
                if run == "second" {
                    "request_changes"
                } else {
                    "approve"
                }
                .into()
            )
        );
        units.push(event.fields["work_unit"].clone());
    }
    assert_ne!(units[0], units[1]);
    assert!(
        !serde_json::to_string(&logs.records())
            .unwrap()
            .contains("private_")
    );
}

#[test]
fn no_retroactive_grant_and_no_log_for_an_uncommitted_turn() {
    struct Reject;
    impl Store for Reject {
        fn commit(&self, journal: &Journal, _: &[String]) -> Result<(), String> {
            if journal
                .checkpoint()
                .state()
                .snapshot
                .history()
                .iter()
                .any(|v| v.ended_ms.is_some())
            {
                return Err("disk full".into());
            }
            Ok(())
        }
    }
    for reject in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Memory::default());
        let (mut request, mut launch) = launch_for(dir.path(), GATE, &store);
        let _spans = record(&mut request);
        let t = request.agent_modules.telemetry().unwrap();
        let logs = reject.then(|| t.record_workflow("test"));
        if reject {
            launch.store = Arc::new(Reject);
        }
        let (control, rx) = spawn(request, launch);
        let mut late = None;
        for event in rx {
            match event {
                RunnerEvent::ApprovalRequested { gate_id, .. } => {
                    late = Some(t.record_workflow("late"));
                    assert!(control.resolve_gate(&gate_id, GateDecision::Approve { note: None }));
                }
                RunnerEvent::RunFinished { status, .. } => assert_eq!(
                    status,
                    if reject {
                        RunExecutionState::Failed
                    } else {
                        RunExecutionState::Succeeded
                    }
                ),
                _ => {}
            }
        }
        assert!(late.unwrap().records().is_empty());
        if let Some(logs) = logs {
            assert_eq!(logs.records().len(), 1);
            assert_eq!(logs.records()[0].event_name(), "run.metadata");
        } else {
            assert!(
                store.0.lock().unwrap().iter().all(|j| j
                    .checkpoint()
                    .host()
                    .workflow_logs
                    .is_none())
            );
        }
    }
}

#[test]
fn frozen_composite_logs_only_the_approved_version_in_the_profile_store() {
    use crate::tests::{git_ok, repo_with_origin};
    use factory_storage::{JournalStore, ProjectDatabase};
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(dir.path());
    fs::write(repo.join("draft.txt"), "PRIVATE_DRAFT").unwrap();
    let head = git_ok(&repo, &["rev-parse", "HEAD"]);
    let profile =
        factory_config::profile::Launch::isolated_dev(dir.path(), Some("event-test")).unwrap();
    let profile = profile.profile().unwrap();
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let project = db.register_project("repo", &repo, "main", "").unwrap();
    let workflow = r#"
id: test
initial: draft
states:
  draft:
    invoke:
      id: submit
      src: composite/review
      onDone: {target: done}
  done: {type: final}
"#;
    let child = include_str!("../../../../../examples/workflow-events/review.yaml");
    let bundle = DefinitionBundle::new()
        .with_workflow("test", workflow)
        .with_composite("review", child);
    let registry = Registry::default();
    let frozen = Catalog::load(None, &bundle, &[], registry.clone())
        .freeze("test")
        .unwrap();
    let mut request = crate::tests::tool_only_request(
        &repo,
        crate::tests::NO_WORK,
        profile.home().run_dir("run-tools"),
    );
    request.workflow = WorkflowDef::from_frozen(&frozen).unwrap();
    request.project_id = project.id;
    request.use_isolated_worktrees = false;
    let spans = record(&mut request);
    let t = request.agent_modules.telemetry().unwrap();
    let logs = t.record_workflow("local");
    let events = launch_events(
        request,
        Launch {
            frozen,
            registry,
            journal: None,
            store: Arc::new(JournalStore::new(Arc::new(Mutex::new(db)), project.id)),
            task: String::new(),
            input_keys: vec![],
        },
    );
    assert!(
        matches!(
            events.last(),
            Some(RunnerEvent::RunFinished {
                status: RunExecutionState::Succeeded,
                ..
            })
        ),
        "{:?}",
        events.last()
    );
    let records = logs.records();
    assert_eq!(records.len(), 2);
    let Data::Metadata(launch) = &records[0].data else {
        panic!()
    };
    assert_eq!(
        launch.composites[0].source_sha256,
        Some(format!("{:x}", Sha256::digest(child)))
    );
    let repository = launch.repository.as_ref().unwrap();
    assert_eq!(repository.base_commit.as_deref(), Some(head.as_str()));
    assert_eq!(repository.dirty, Some(true));
    assert!(repository.snapshot_sha256.is_some());
    assert!(git_ok(&repo, &["diff", "--cached"]).is_empty());
    let Data::Event(event) = &records[1].data else {
        panic!()
    };
    assert_eq!(event.name, "publishing.reviewed");
    assert_eq!(event.kind, OccurrenceKind::Transition);
    assert_eq!(event.provenance, Provenance::OperatorChoice);
    assert_eq!(
        event.execution.step_id.as_deref(),
        Some("publishing.signoff")
    );
    let composite = spans
        .spans()
        .into_iter()
        .find(|s| s.operation == Op::Composite)
        .unwrap();
    assert_eq!(
        event.execution.composite_path,
        [composite.fields.step_id.unwrap()]
    );
    let Attribute::ArtifactVersion(version) = &event.fields["draft"] else {
        panic!()
    };
    let db = ProjectDatabase::open_profile(profile).unwrap();
    assert_eq!(
        db.read_artifact(project.id, "run-tools", version).unwrap(),
        b"PRIVATE_DRAFT"
    );
    assert!(
        !serde_json::to_string(&records)
            .unwrap()
            .contains("PRIVATE_DRAFT")
    );
}

#[test]
fn isolated_run_keeps_the_failed_attempt_when_no_provider_can_dispatch() {
    use crate::tests::{git_ok, repo_with_origin};
    use factory_module_api::issues::WorkKind;
    use factory_modules::telemetry::Failure;
    use factory_types::{ProjectSourceId, WorkKey};
    let dir = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(dir.path());
    fs::write(repo.join("draft"), "uncommitted").unwrap();
    let head = git_ok(&repo, &["rev-parse", "HEAD"]);
    let store = Arc::new(Memory::default());
    let (mut request, launch) = launch_for(
        &repo,
        r#"
id: test
meta:
  bruk:
    telemetry:
      schema_version: 1
      events:
        example.started: {fields: {}}
        example.unavailable: {fields: {}}
initial: work
states:
  work:
    type: parallel
    states:
      notify:
        initial: begin
        states:
          begin:
            always: {target: send, meta: {bruk: {emit: {example.started: {}}}}}
          send:
            invoke:
              id: comment
              src: bruk.comment
              input: {body: Private}
              onError: {target: sent, meta: {bruk: {emit: {example.unavailable: {}}}}}
          sent: {type: final}
      other:
        initial: finished
        states:
          finished: {type: final}
    onDone: {target: done}
  done: {type: final}
"#,
        &store,
    );
    request.runtime_root = dir.path().join("runtime");
    request.use_isolated_worktrees = true;
    request.work_key = Some(WorkKey::new(
        ProjectSourceId::new("missing"),
        WorkKind::Issue,
        7,
    ));
    let spans = record(&mut request);
    let t = request.agent_modules.telemetry().unwrap();
    let logs = t.record_workflow("workflow");
    let events = launch_events(request, launch);
    assert!(
        matches!(
            events.last(),
            Some(RunnerEvent::RunFinished {
                status: RunExecutionState::Succeeded,
                ..
            })
        ),
        "{:?}",
        events.last()
    );
    let records = logs.records();
    assert_eq!(
        records.iter().map(|r| r.event_name()).collect::<Vec<_>>(),
        ["run.metadata", "example.started", "example.unavailable"]
    );
    let Data::Metadata(launch) = &records[0].data else {
        panic!()
    };
    let repository = launch.repository.as_ref().unwrap();
    assert_eq!(repository.base_commit.as_deref(), Some(head.as_str()));
    assert!(repository.dirty.is_none());
    assert!(repository.snapshot_sha256.is_none());
    let Data::Event(start) = &records[1].data else {
        panic!()
    };
    assert!(start.execution.step_execution_id.is_none());
    let Data::Event(event) = &records[2].data else {
        panic!()
    };
    assert_eq!(event.execution.outcome, Some(End::Failure));
    assert_eq!(event.execution.failure, Some(Failure::Unavailable));
    assert!(event.execution.lane_id.is_some());
    assert_eq!(event.execution.lane_id, start.execution.lane_id);
    assert!(event.execution.duration_ns.is_some());
    assert!(spans.spans().iter().any(|span| span.operation == Op::Step
        && span.outcome == End::Failure
        && Some(&span.context) == records[2].trace.as_ref()));
}

#[test]
fn a_composite_model_and_its_event_share_the_same_opaque_step_id() {
    use factory_workflow_runtime::journal::RecoveryEvents;
    let dir = tempfile::tempdir().unwrap();
    let mut request =
        crate::tests::tool_only_request(dir.path(), crate::tests::NO_WORK, dir.path().join("rt"));
    let mut registry = Registry::default();
    let bundle = DefinitionBundle::new()
        .with_workflow(
            "test",
            r#"
id: test
meta:
  bruk:
    telemetry:
      schema_version: 1
      events:
        example.returned: {fields: {}}
initial: work
states:
  work:
    type: parallel
    states:
      main:
        initial: call
        states:
          call:
            invoke:
              id: child
              src: composite/review
              onDone: {target: returned, meta: {bruk: {emit: {example.returned: {}}}}}
          returned: {type: final}
      other:
        initial: finished
        states:
          finished: {type: final}
    onDone: {target: done}
  done: {type: final}
"#,
        )
        .with_composite(
            "review",
            r#"
id: review
meta:
  bruk:
    telemetry:
      schema_version: 1
      events:
        example.reviewed: {fields: {}}
initial: review
states:
  review:
    invoke:
      id: check
      src: bruk.agent
      input: {provider: claude, prompt: Review.}
      onDone: {target: done, meta: {bruk: {emit: {example.reviewed: {}}}}}
  done: {type: final}
"#,
        );
    let frozen = Catalog::load(None, &bundle, &[], registry.clone())
        .freeze("test")
        .unwrap();
    request.workflow = WorkflowDef::from_frozen(&frozen).unwrap();
    let _spans = record(&mut request);
    let t = request.agent_modules.telemetry().unwrap();
    let logs = t.record_workflow("local");
    let trace = trace::Trace::start(&request, None);
    let mut producer =
        events::Logs::prepare(&frozen, &request.run_id, &mut registry, None, &trace).unwrap();
    let host = HostState {
        workflow_logs: producer.freeze(&frozen, &request),
        ..Default::default()
    };
    let mut session = Session::start(frozen, &registry, &request.run_id, json!({}), 0).unwrap();
    let store = Memory::default();
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    producer.launched(&host, &mut session, journal.revision());
    let mut session = journal.checkpoint().restore(&registry).unwrap();
    let work = session.execution.pending()[0].id.clone();
    session.apply(Event::Completed(work, json!({}))).unwrap();
    journal
        .commit(&session, &host, Phase::Completed, &store, &[])
        .unwrap();
    producer.committed(&mut session, journal.revision());
    let records = logs.records();
    let Data::Metadata(launch) = &records[0].data else {
        panic!()
    };
    let Data::Event(event) = &records[1].data else {
        panic!()
    };
    let Data::Event(parent) = &records[2].data else {
        panic!()
    };
    assert_eq!(parent.name, "example.returned");
    assert!(parent.execution.lane_id.is_some());
    assert_eq!(parent.execution.lane_id, event.execution.lane_id);
    assert!(event.execution.step_id.is_some());
    assert_eq!(event.execution.step_id, launch.models[0].step_id);
    assert_ne!(
        event.execution.step_id,
        Some(t.opaque("step", "review/check"))
    );
}

#[test]
fn live_event_permissions_limit_the_launch_checkpoint_independently_of_traces() {
    use factory_module_api::secret::SecretString;

    for metadata in ["", "workflow.source_sha256, settings.step_timeout_seconds"] {
        let dir = tempfile::tempdir().unwrap();
        let receiver = OtlpReceiver::default();
        let host = Arc::new(ModuleHost::start(
            receiver.attach(ModuleHostConfig::new(dir.path().join("modules"))),
            vec![],
        ));
        let mut page = host.telemetry_page().unwrap();
        let declaration = json!({"schema_version":1,"events":{"document.reviewed":{"fields":{}}}});
        for (field, value) in [
            ("enabled", json!(true)),
            ("host.logs", json!(true)),
            ("host.events", json!(declaration.to_string())),
            (
                "host.metadata",
                json!("workflow.source_sha256, system.cpu_model"),
            ),
            ("logs.events", json!(declaration.to_string())),
            ("logs.metadata", json!(metadata)),
            ("logs.endpoint", json!("https://collector.invalid/v1/logs")),
        ] {
            page.values.insert(field.into(), value);
        }
        page.refresh_workflow_permissions("logs.endpoint");
        page.values.insert("logs.logs".into(), json!(true));
        page.refresh_workflow_permissions("logs.logs");
        host.save_telemetry(&page, [SecretString::new(""), SecretString::new("")])
            .unwrap();
        let store = Arc::new(Memory::default());
        let (mut request, launch) = launch_for(dir.path(), GATE, &store);
        request.agent_modules = AgentModules::new(ModuleHostSlot::running(host.clone()), []);
        let result = launch_events(request, launch);
        assert!(matches!(
            result.last(),
            Some(RunnerEvent::RunFinished {
                status: RunExecutionState::Succeeded,
                ..
            })
        ));
        let journal = store.0.lock().unwrap().last().unwrap().clone();
        let saved = journal.checkpoint().host();
        assert!(saved.trace.is_none());
        let logs = saved.workflow_logs.as_ref().unwrap();
        assert_eq!(logs.routes, host.telemetry.workflow_routes());
        let Data::Metadata(snapshot) = &logs.metadata.data else {
            panic!()
        };
        let mut expected = json!({"partial":true});
        if !metadata.is_empty() {
            expected["workflow"] =
                json!({"source_sha256":journal.checkpoint().frozen().workflow.revision});
        }
        assert_eq!(json!(snapshot), expected);
        assert_eq!(
            host.telemetry.workflow_allows(&logs.routes, "run.metadata"),
            !metadata.is_empty()
        );
        host.telemetry.shutdown_and_wait_for_tests();
        let mut received = Vec::new();
        for post in receiver.requests.try_iter() {
            assert_eq!(post.url, "https://collector.invalid/v1/logs");
            let records = &post.body["resourceLogs"][0]["scopeLogs"][0]["logRecords"];
            received.extend_from_slice(records.as_array().unwrap());
            let bytes = String::from_utf8(post.bytes).unwrap();
            for private in [
                "private_doc",
                "answer",
                "work_unit",
                "cpu_model",
                "traceId",
                "spanId",
                "signature",
            ] {
                assert!(!bytes.contains(private));
            }
        }
        assert_eq!(received.len(), 1 + usize::from(!metadata.is_empty()));
        assert_eq!(received.last().unwrap()["eventName"], "document.reviewed");
        if !metadata.is_empty() {
            assert_eq!(received[0]["eventName"], "run.metadata");
            assert!(
                received[0]
                    .to_string()
                    .contains(&journal.checkpoint().frozen().workflow.revision)
            );
        }
    }
}

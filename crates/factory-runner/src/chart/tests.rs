use super::*;
mod output;
mod workflow_events;
use factory_module_api::definitions::DefinitionBundle;
use factory_modules::testing::OtlpReceiver;
use factory_workflows::events::{Data, Provenance};
use factory_workflows::{catalog::Catalog, registry::Registry};

#[derive(Default)]
pub(crate) struct Memory(Mutex<Vec<Journal>>, Mutex<Vec<RunnerEvent>>);
impl Store for Memory {
    fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String> {
        journal.verify()?;
        for event in events {
            self.1
                .lock()
                .unwrap()
                .push(RunnerEvent::from_history_json(event).unwrap());
        }
        self.0.lock().unwrap().push(journal.clone());
        Ok(())
    }
}

pub(crate) fn run(request: WorkflowRunRequest, registry: Registry, yaml: &str) -> Session {
    let (session, held) = controlled(request, registry, yaml, |_, _| {});
    assert!(held.is_none(), "{held:?}");
    session
}

fn controlled(
    request: WorkflowRunRequest,
    registry: Registry,
    yaml: &str,
    operator: impl FnOnce(RunControlHandle, mpsc::Receiver<RunnerEvent>) + Send,
) -> (Session, Option<Box<RunHeldAt>>) {
    let catalog = Catalog::load(
        None,
        &DefinitionBundle::new().with_workflow("test", yaml),
        &[],
        registry.clone(),
    );
    assert!(catalog.diagnostics.is_empty(), "{:?}", catalog.diagnostics);
    let session = Session::start(
        catalog.freeze("test").unwrap(),
        &registry,
        &request.run_id,
        json!({}),
        0,
    )
    .unwrap();
    let command_path = run_command_path(&request);
    let (tx, events) = crate::recording::EventSender::channel(0);
    let (live, rx) = mpsc::channel();
    let env = StepEnv {
        store: None,
        telemetry: None,
        waited_ns: 0,
        request: &request,
        command_path: &command_path,
        control: RunControlHandle::new(),
        tx: &tx,
        working_dir: request.project_root.clone(),
        lane: None,
        branch_name: "main",
        is_isolated_worktree: false,
        shared_working_dir: false,
        diff_base: RunDiffBase::default(),
        secrets_cache: RunSecretsCache::new(),
        redactor: SecretRedactor::empty(),
        run_secrets: vec![],
        usage: RunUsageTotals::default(),
    };
    let host = HostState::default();
    let store = Memory::default();
    let journal = Journal::start(&session, &host, &store, &[]).unwrap();
    let mut trace = trace::Trace::start(&request, None);
    trace.executing(false);
    let mut d = Driver {
        logs: None,
        trace: &mut trace,
        diagram: history::diagram(&session, &registry).unwrap(),
        lanes: ChartLanes::new(request.runtime_root(), request.project_root.clone()),
        env,
        session,
        host,
        journal,
        store: &store,
        events,
        live: &live,
        batch: vec![],
        after_commit: vec![],
        recording: Default::default(),
        waiting_reviews: Default::default(),
        running: Default::default(),
        started: Instant::now(),
        start_ms: 0,
        held: None,
        uncertain: false,
        fatal: None,
        failed_step_index: None,
        limit: request.parallel_steps,
    };
    std::thread::scope(|scope| {
        let control = d.env.control.clone();
        scope.spawn(move || operator(control, rx));
        d.drive().unwrap();
    });
    (d.session, d.held)
}

#[test]
fn launched_commands_supply_data_even_for_nonzero_exits() {
    let dir = tempfile::tempdir().unwrap();
    let request =
        crate::tests::tool_only_request(dir.path(), crate::tests::NO_WORK, dir.path().join("rt"));
    let run = run(
        request,
        Registry::default(),
        r#"
id: test
initial: a
states:
  a:
    invoke:
      id: test
      src: bruk.shell
      input: {command: 'sleep 0.05; echo once >> log; echo fault >&2; exit 127'}
      onDone:
      - guard: {type: bruk.when, params: {expr: event.output.exit_code == 127}}
        target: b
  b:
    invoke:
      id: second
      src: bruk.shell
      input: {command: 'echo twice >> log; exit 1'}
      onDone:
      - guard: {type: bruk.when, params: {expr: event.output.exit_code == 1}}
        target: report
  report:
    invoke:
      id: note
      src: bruk.comment
      input: {body: "{{ steps.test.stderr }}"}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    assert_eq!(
        run.execution.status(),
        Status::Done,
        "{:?}",
        run.execution.error()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("log")).unwrap(),
        "once\ntwice\n"
    );
    assert_eq!(run.execution.history()[2].work.input["body"], "fault");
}

#[test]
fn launch_error_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let request = crate::tests::tool_only_request(
        &dir.path().join("missing"),
        crate::tests::NO_WORK,
        dir.path().join("rt"),
    );
    let run = run(
        request,
        Registry::default(),
        r#"
id: test
initial: a
states:
  a:
    invoke:
      id: cannot_start
      src: bruk.shell
      input: {command: echo}
      onError: {target: done}
  done: {type: final}
"#,
    );
    assert_eq!(run.execution.status(), Status::Done);
    assert!(matches!(
        run.execution.history()[0].result,
        factory_workflow_runtime::execution::VisitResult::Failed(_)
    ));
}

#[test]
fn pause_cannot_acknowledge_a_failed_save_or_beat_stop() {
    struct Boundary {
        control: RunControlHandle,
        stop: bool,
        memory: Arc<Memory>,
    }
    impl Store for Boundary {
        fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String> {
            if journal.phase() == Phase::Paused {
                if self.stop {
                    self.control.stop();
                } else {
                    return Err("disk full".into());
                }
            }
            self.memory.commit(journal, events)
        }
    }
    let yaml = r#"
id: test
initial: a
states:
  a:
    invoke: {id: once, src: bruk.shell, input: {command: touch wrong}, onDone: {target: done}}
  done: {type: final}
"#;
    for stop in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let memory = Arc::new(Memory::default());
        let (req, mut launch) = launch_for(dir.path(), yaml, &memory);
        let control = RunControlHandle::new();
        control.pause();
        launch.store = Arc::new(Boundary {
            control: control.clone(),
            stop,
            memory: memory.clone(),
        });
        let (_, rx) = launch::spawn_with_control(req, launch, control);
        let Some(RunnerEvent::RunFinished {
            status, summary, ..
        }) = rx.into_iter().last()
        else {
            panic!("missing acknowledgement");
        };
        assert!(!dir.path().join("wrong").exists());
        let phase = memory.0.lock().unwrap().last().unwrap().phase();
        if stop {
            assert_eq!(status, RunExecutionState::Stopped);
            assert_eq!(phase, Phase::Stopped);
        } else {
            assert_eq!(status, RunExecutionState::Interrupted);
            assert!(summary.contains("disk full"));
            assert_eq!(phase, Phase::Running);
        }
    }
}

#[test]
fn pause_queues_a_real_gate_answer_until_unpaused() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = r#"
id: test
initial: gate
states:
  gate:
    invoke:
      id: review
      src: bruk.gate
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: action
        - target: done
  action:
    invoke: {id: record, src: bruk.shell, input: {command: touch record}, onDone: {target: done}}
  done: {type: final}
"#;
    let store = Arc::new(Memory::default());
    let (req, launch) = launch_for(dir.path(), yaml, &store);
    let (control, rx) = spawn(req, launch);
    let gate = loop {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } =
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        {
            control.pause();
            break gate_id;
        }
    };
    assert!(matches!(
        rx.into_iter().last(),
        Some(RunnerEvent::RunFinished {
            status: RunExecutionState::Paused,
            ..
        })
    ));
    assert!(!dir.path().join("record").exists());
    let journal = store.0.lock().unwrap().last().unwrap().clone();
    assert_eq!(journal.phase(), Phase::Paused);
    assert!(journal.issued().is_empty());
    let journal = journal
        .answering(
            &gate,
            &GateAnswer::RequestChanges {
                note: Some("revise".into()),
            },
        )
        .unwrap();
    let (req, mut launch) = launch_for(dir.path(), yaml, &store);
    launch.journal = Some(journal);
    let events = launch_events(req, launch);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RunnerEvent::ApprovalRequested { .. }))
    );
    assert!(dir.path().join("record").exists());
}

#[test]
fn stop_does_not_run_the_error_handler_and_timeout_drops_the_late_callback() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = r#"
id: test
initial: gate
states:
  gate:
    invoke:
      id: review
      src: bruk.gate
      timeout: 200ms
      onTimeout: {target: done}
      onError: {target: failed}
  failed:
    invoke: {id: bad, src: bruk.shell, input: {command: touch wrong}, onDone: {target: done}}
  done: {type: final}
"#;
    for stop in [true, false] {
        let request = crate::tests::tool_only_request(
            dir.path(),
            crate::tests::NO_WORK,
            dir.path().join("rt"),
        );
        let (session, held) = controlled(request, Registry::default(), yaml, |control, rx| {
            if !stop {
                return;
            }
            while let Ok(event) = rx.recv_timeout(Duration::from_secs(3)) {
                if matches!(event, RunnerEvent::ApprovalRequested { .. }) {
                    control.stop();
                    return;
                }
            }
            control.stop();
        });
        assert!(held.is_none());
        assert_eq!(
            session.execution.status(),
            if stop { Status::Stopped } else { Status::Done }
        );
        assert!(!dir.path().join("wrong").exists());
    }
}

#[test]
fn an_agent_only_needed_on_error_does_not_block_launch() {
    for blocked in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let request = crate::tests::tool_only_request(
            dir.path(),
            crate::tests::NO_WORK,
            dir.path().join("rt"),
        );
        request.access.set(BTreeMap::from([(
            StepAgent {
                provider: request.default_provider.clone(),
                model: None,
            },
            AgentHold {
                needs_sign_in: true,
                cause: "signed out".into(),
            },
        )]));
        let (session, held) = controlled(
            request,
            Registry::default(),
            &r#"
id: test
initial: start
states:
  start:
    invoke:
      id: prepare
      src: bruk.shell
      input: {command: touch ran}
      onDone: {target: SUCCESS}
      onError: {target: agent}
  agent:
    invoke: {id: write, src: bruk.agent, input: {prompt: write}, onDone: {target: done}}
  done: {type: final}
"#
            .replace("SUCCESS", if blocked { "agent" } else { "done" }),
            |_, _| {},
        );
        assert_eq!(held.is_some(), blocked);
        assert_eq!(dir.path().join("ran").exists(), !blocked);
        assert_eq!(
            session.execution.status(),
            if blocked {
                Status::Active
            } else {
                Status::Done
            }
        );
    }
}

fn launch_for(dir: &Path, yaml: &str, store: &Arc<Memory>) -> (WorkflowRunRequest, Launch) {
    let registry = Registry::default();
    let catalog = Catalog::load(
        None,
        &DefinitionBundle::new().with_workflow("test", yaml),
        &[],
        registry.clone(),
    );
    let frozen = catalog.freeze("test").unwrap();
    let mut request = crate::tests::tool_only_request(dir, crate::tests::NO_WORK, dir.join("rt"));
    request.use_isolated_worktrees = false;
    request.workflow = WorkflowDef::from_frozen(&frozen).unwrap();
    let launch = Launch {
        frozen,
        registry,
        journal: None,
        store: store.clone(),
        task: "original".into(),
        input_keys: vec![],
    };
    (request, launch)
}

fn record(request: &mut WorkflowRunRequest) -> factory_modules::telemetry::Recording {
    let config = factory_modules::ModuleHostConfig::new(request.runtime_root.join("modules"));
    let host = Arc::new(factory_modules::ModuleHost::start(config, vec![]));
    let sink = host.telemetry.record("test");
    request.agent_modules = AgentModules::new(factory_modules::ModuleHostSlot::running(host), []);
    sink
}

fn launch_events(request: WorkflowRunRequest, launch: Launch) -> Vec<RunnerEvent> {
    let (control, rx) = spawn(request, launch);
    let mut events = vec![];
    loop {
        let event = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = &event {
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
        let end = matches!(event, RunnerEvent::RunFinished { .. });
        events.push(event);
        if end {
            return events;
        }
    }
}

#[test]
fn resume_reopens_original_gate_and_cannot_apply_a_later_edit() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Memory::default());
    let yaml = r#"
id: test
meta:
  bruk:
    telemetry:
      schema_version: 1
      workflow_id: publishing.review
      steps: {review/pending/gate/approve: publishing.signoff}
      events:
        publishing.approved: {fields: {}}
initial: review
states:
  review:
    type: parallel
    states:
      pending:
        initial: gate
        states:
          gate:
            invoke:
              id: approve
              src: bruk.gate
              onDone: {target: done, meta: {bruk: {emit: {publishing.approved: {}}}}}
          done: {type: final}
      finished:
        initial: done
        states:
          done: {type: final}
    onDone: {target: run}
  run:
    invoke:
      id: record
      src: bruk.shell
      input: {command: 'echo original >> record'}
      onDone: {target: done}
  done: {type: final}
"#;
    let (mut req, launch) = launch_for(dir.path(), yaml, &store);
    let first = record(&mut req);
    let initial_logs = req
        .agent_modules
        .telemetry()
        .unwrap()
        .record_workflow("local");
    let (control, rx) = spawn(req, launch);
    let gate_id = loop {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } =
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        {
            break gate_id;
        }
    };
    control.interrupt();
    let _: Vec<_> = rx.into_iter().collect();
    let journal = store.0.lock().unwrap().last().unwrap().clone();
    let checkpoint = journal.checkpoint();
    let metadata = initial_logs.records();
    assert_eq!(metadata.len(), 1, "a held gate has no answer yet");
    assert_eq!(
        metadata[0],
        checkpoint.host().workflow_logs.as_ref().unwrap().metadata
    );
    let Data::Metadata(snapshot) = &metadata[0].data else {
        panic!()
    };
    assert_eq!(
        snapshot.workflow.as_ref().unwrap().source_sha256.as_ref(),
        Some(&checkpoint.frozen().workflow.revision)
    );
    assert_eq!(
        snapshot.frozen_execution_sha256.as_ref(),
        Some(&checkpoint.frozen().digest)
    );
    assert!(first.spans().iter().all(|s| s.operation != Op::Run));
    assert!(first.spans().iter().any(|s| s.outcome == End::Interrupted));
    assert!(!dir.path().join("record").exists());
    let session = checkpoint.restore(&Registry::default()).unwrap();
    let mut host = checkpoint.host().clone();
    let work = session.execution.pending()[0].clone();
    assert_eq!(gate_id, work.gate_id().unwrap());
    host.gate_answers
        .insert(gate_id, GateAnswer::Approve { note: None });
    let mut held = journal.clone();
    held.undispatched(&work.id);
    held.commit(&session, &host, Phase::Held, store.as_ref(), &[])
        .unwrap();
    let (mut req, mut launch) = launch_for(dir.path(), &yaml.replace("original", "edited"), &store);
    req.resume = Some(resume_info(&host));
    assert_ne!(launch.frozen.digest, checkpoint.frozen().digest);
    launch.frozen = checkpoint.frozen().clone();
    let second = record(&mut req);
    let t = req.agent_modules.telemetry().unwrap();
    let late = t.record("different-destination");
    let logs = t.record_workflow("local");
    let new_logs = t.record_workflow("different-destination");
    let failed = factory_runner_api::telemetry::recovery(&t, &held).unwrap();
    failed.finish(End::Failure);
    launch.journal = Some(serde_json::from_slice(&serde_json::to_vec(&held).unwrap()).unwrap());
    let events = launch_events(req, launch);
    let spans = second.spans();
    let root = spans.last().unwrap();
    assert_eq!(root.operation, Op::Run);
    assert_eq!(root.start_ns, host.trace.as_ref().unwrap().start_ns);
    assert!(
        spans
            .iter()
            .any(|s| s.operation == Op::Recovery && s.outcome == End::Failure)
    );
    assert!(
        first
            .spans()
            .iter()
            .chain(spans.iter())
            .all(|s| s.context.trace_id == root.context.trace_id)
    );
    assert!(late.records().is_empty());
    assert_eq!(spans.iter().filter(|s| s.operation == Op::Lane).count(), 1);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RunnerEvent::ApprovalRequested { .. }))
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
    assert_eq!(
        fs::read_to_string(dir.path().join("record")).unwrap(),
        "original\n"
    );
    let guard = store.0.lock().unwrap();
    let last = guard.last().unwrap();
    assert_eq!(last.phase(), Phase::Completed);
    assert_eq!(last.checkpoint().host().rows.len(), 2);
    assert_eq!(
        last.checkpoint()
            .host()
            .workflow_logs
            .as_ref()
            .unwrap()
            .metadata,
        metadata[0]
    );
    assert!(new_logs.records().is_empty());
    let logs = logs.records();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].run_id, metadata[0].run_id);
    let Data::Event(answer) = &logs[0].data else {
        panic!()
    };
    assert_eq!(answer.name, "publishing.approved");
    assert_eq!(answer.provenance, Provenance::OperatorChoice);
    assert_eq!(
        answer.execution.step_id.as_deref(),
        Some("publishing.signoff")
    );
    assert_eq!(
        answer.execution.workflow_id.as_deref(),
        Some("publishing.review")
    );
    assert_eq!(
        answer.execution.step_execution_id,
        Some(t.step_execution_id(&work.id.attempt))
    );
    assert_eq!(
        answer.execution.gate_id,
        Some(t.opaque("gate", &work.gate_id().unwrap()))
    );
    assert!(answer.execution.lane_id.is_some());
    assert!(
        spans
            .iter()
            .any(|s| s.operation == Op::Step && Some(&s.context) == logs[0].trace.as_ref())
    );
}

#[test]
fn retry_after_restart_preserves_row_and_replaces_the_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Memory::default());
    let yaml = r#"
id: test
meta:
  bruk:
    telemetry:
      schema_version: 1
      steps: {check/check: example.check}
      events:
        example.checked: {fields: {}}
        example.failed: {fields: {}}
initial: first
states:
  first:
    invoke:
      id: once
      src: bruk.shell
      input: {command: 'echo first >> log'}
      onDone: {target: check}
  check:
    meta: {bruk: {on_completion: {check: {example.checked: {}}}}}
    invoke:
      id: check
      src: bruk.shell
      input: {command: 'echo check >> log; test -e allow'}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - target: failure
          meta: {bruk: {emit: {example.failed: {}}}}
  failure:
    invoke: {id: error, src: bruk.fail, input: {message: denied}}
  done: {type: final}
"#;
    let mut retry = None;
    let mut attempts = std::collections::BTreeSet::new();
    let mut spans = Vec::new();
    let mut records = Vec::new();
    let receiver = OtlpReceiver::default();
    for attempt in 0..3 {
        let (mut req, mut launch) = launch_for(dir.path(), yaml, &store);
        if attempt > 0 {
            let saved = store.0.lock().unwrap().last().unwrap().clone();
            launch.journal =
                Some(serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap());
            req.resume = retry.take();
        }
        if attempt == 2 {
            fs::write(dir.path().join("allow"), "").unwrap()
        }
        let host = Arc::new(factory_modules::ModuleHost::start(
            receiver.attach(factory_modules::ModuleHostConfig::new(
                req.runtime_root.join("modules"),
            )),
            vec![],
        ));
        let sink = host.telemetry.record("test");
        let logs = host.telemetry.record_workflow("local");
        // The second execution has no direct export. Reconnecting must
        // neither change the original identity nor replay the missed attempt.
        if attempt != 1 {
            host.direct_otlp(
                OtlpReceiver::TRACES,
                "test",
                factory_modules::telemetry::Grant {
                    traces: true,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        }
        req.agent_modules =
            AgentModules::new(factory_modules::ModuleHostSlot::running(host.clone()), []);
        let events = launch_events(req, launch);
        host.telemetry.shutdown_and_wait_for_tests();
        spans.extend(sink.spans());
        records.extend(logs.records());
        let saved = store.0.lock().unwrap().last().unwrap().clone();
        let host = saved.checkpoint().host();
        assert!(
            !serde_json::to_string(host)
                .unwrap()
                .contains(OtlpReceiver::TRACES)
        );
        assert!(attempts.insert(host.rows[&1].attempt.clone()));
        let view = run_view_from_history("app", "test", 1, store.1.lock().unwrap().iter());
        let visits: Vec<_> = view.facts.tries.iter().filter(|t| t.row == 1).collect();
        assert_eq!(visits.len(), attempts.len());
        assert_eq!(visits.last().unwrap().ordinal, visits.len());
        let description = factory_workflows::run_description::Description::from_view(&view);
        let checks = description
            .visits
            .iter()
            .filter(|v| v.row == 1)
            .collect::<Vec<_>>();
        assert_eq!(checks.len(), attempts.len());
        for (n, check) in checks.iter().enumerate() {
            assert_eq!(check.record(&view), Some(visits[n]));
            assert_eq!(check.actor.as_deref(), Some("This Mac"));
            assert_eq!(check.calls, 1);
            assert_eq!(check.label(), if n < 2 { "Didn’t pass" } else { "Done" });
        }
        assert!(visits.iter().all(|t| attempts.contains(&t.id)));
        assert_eq!(host.workflow_logs.as_ref().unwrap().metadata, records[0]);
        if attempt < 2 {
            assert_eq!(saved.phase(), Phase::Failed, "{:?}", events.last());
            let report = events
                .into_iter()
                .find_map(|e| {
                    if let RunnerEvent::RunFailedAtStep { report } = e {
                        Some(report)
                    } else {
                        None
                    }
                })
                .unwrap();
            assert_eq!(report.step.index, 1);
            retry = Some(report.resume);
        } else {
            assert_eq!(saved.phase(), Phase::Completed, "{:?}", events.last());
            assert_eq!(host.rows.len(), 2, "{:?}", host.rows);
            assert_eq!(host.next_step_index, 3);
            assert_eq!(host.rows[&1].path.id(), Some("check"));
        }
    }
    assert_eq!(
        records.iter().map(|r| r.event_name()).collect::<Vec<_>>(),
        [
            "run.metadata",
            "example.checked",
            "example.failed",
            "example.checked",
            "example.failed",
            "example.checked"
        ]
    );
    let mut ids = std::collections::BTreeSet::new();
    let mut executions = std::collections::BTreeSet::new();
    for (i, record) in records.iter().enumerate() {
        assert!(ids.insert(&record.event_id));
        assert_eq!(record.run_id, records[0].run_id);
        assert!(record.observed_ns >= record.occurred_ns);
        let Data::Event(event) = &record.data else {
            continue;
        };
        let span = spans
            .iter()
            .find(|s| s.operation == Op::Step && Some(&s.context) == record.trace.as_ref())
            .unwrap();
        assert_eq!(
            event.execution.step_execution_id,
            span.fields.step_execution_id
        );
        assert_eq!(event.execution.step_id.as_deref(), Some("example.check"));
        assert_eq!(event.execution.step_attempt, Some((i as u32).div_ceil(2)));
        assert_eq!(
            event.execution.outcome,
            Some(if i < 5 { End::Failure } else { End::Success })
        );
        assert_eq!(
            event.execution.environment,
            Some(factory_workflows::events::Environment::Local)
        );
        assert_eq!(
            event.execution.conditions.as_ref().unwrap().observed_ns,
            record.occurred_ns
        );
        if i % 2 == 1 {
            assert_eq!(event.provenance, Provenance::HostObservation);
            assert!(executions.insert(&event.execution.step_execution_id));
        } else {
            assert_eq!(event.provenance, Provenance::WorkflowAssertion);
            assert_eq!(record.trace, records[i - 1].trace);
        }
    }
    let root = spans.last().unwrap();
    assert_eq!(root.operation, Op::Run);
    assert!(root.fields.active_ns.unwrap() <= root.end_ns - root.start_ns);
    assert_eq!(spans.iter().filter(|s| s.operation == Op::Run).count(), 1);
    assert_eq!(spans.iter().filter(|s| s.operation == Op::Shell).count(), 4);
    assert_eq!(
        spans
            .iter()
            .filter(
                |s| matches!(s.operation, Op::Workflow | Op::Resume) && s.outcome == End::Failure
            )
            .count(),
        2
    );
    assert!(
        spans
            .iter()
            .all(|s| s.context.trace_id == root.context.trace_id)
    );
    let ids: std::collections::BTreeSet<_> = spans.iter().map(|s| &s.context.span_id).collect();
    assert_eq!(ids.len(), spans.len());
    let received = receiver.into_spans();
    assert!(
        received
            .iter()
            .all(|s| s["traceId"] == root.context.trace_id)
    );
    assert!(received.iter().any(|s| s["spanId"] == root.context.span_id));
    let sent_shells = spans
        .iter()
        .filter(|s| {
            s.operation == Op::Shell && received.iter().any(|v| v["spanId"] == s.context.span_id)
        })
        .count();
    assert_eq!(sent_shells, 3);
    assert_eq!(
        fs::read_to_string(dir.path().join("log")).unwrap(),
        "first\ncheck\ncheck\ncheck\n"
    );
}

/// The coordinator and its workers emit on separate threads. Serialize
/// capture windows and let each assertion select its own run.
pub(crate) fn capture_logs(run: impl FnOnce()) -> Vec<(log::Level, String)> {
    use std::sync::Once;
    type Records = Vec<(log::Level, String)>;
    static INITIALIZE: Once = Once::new();
    static CAPTURE: Mutex<()> = Mutex::new(());
    static RECORDS: Mutex<Option<Records>> = Mutex::new(None);

    struct Recorder;
    impl log::Log for Recorder {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            RECORDS.lock().unwrap().is_some()
        }

        fn log(&self, record: &log::Record<'_>) {
            // HTTP formatting can consult log::log_enabled! recursively.
            // Never hold the recorder lock while formatting an argument.
            let line = record.args().to_string();
            if let Some(records) = RECORDS.lock().unwrap().as_mut() {
                records.push((record.level(), line));
            }
        }

        fn flush(&self) {}
    }

    INITIALIZE.call_once(|| {
        log::set_logger(&Recorder).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
    let _capture = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
    *RECORDS.lock().unwrap() = Some(vec![]);
    run();
    RECORDS.lock().unwrap().take().unwrap()
}

#[test]
fn system_log_keeps_loop_and_handler_decisions_without_step_contents() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Memory::default());
    let (mut req, launch) = launch_for(
        dir.path(),
        r#"
id: test
initial: probe
context: {round: 0}
states:
  probe:
    entry: [{type: bruk.increment, params: {field: round}}]
    invoke:
      id: check
      src: bruk.shell
      input: {command: 'echo private-shell-body'}
      onDone:
        - guard: {type: bruk.attempts_left, params: {field: round, limit: 2}}
          target: probe
          reenter: true
        - target: discard
  discard:
    invoke:
      id: rollback
      src: bruk.reset
      onError: {target: report}
  report:
    invoke:
      id: note
      src: bruk.comment
      input: {body: private-comment-text}
      onDone: {target: done}
  done: {type: final}
"#,
        &store,
    );
    req.run_id = "log-loop".into();
    req.use_isolated_worktrees = true;
    let records = capture_logs(|| {
        let events = launch_events(req, launch);
        assert!(matches!(
            events.last(),
            Some(RunnerEvent::RunFinished {
                status: RunExecutionState::Succeeded,
                ..
            })
        ));
    });
    let lines = records
        .iter()
        .filter(|(level, text)| *level <= log::Level::Info && text.contains("run_id=log-loop "))
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for event in [
        "workflow.worktree.skipped",
        "workflow.step.start run_id=log-loop step_index=0",
        "workflow.loop.judged run_id=log-loop loop=probe",
        "max=2 result=again",
        "max=2 result=out_of_attempts",
        "workflow.branch.taken run_id=log-loop branch=probe case=[discard]",
        "workflow.step.failed run_id=log-loop step_index=",
        "step=discard/rollback retryable=false err=workspace",
        "workflow.step.handled run_id=log-loop step=discard handler=onError",
        "workflow.step.issue_skipped",
    ] {
        assert!(lines.contains(event), "missing {event} in {lines}");
    }
    assert!(!lines.contains("private-"));
}

#[test]
fn system_log_follows_a_retry_into_parallel_gates_without_their_contents() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Memory::default());
    let (mut req, launch) = launch_for(
        dir.path(),
        r#"
id: test
initial: probe
states:
  probe:
    invoke:
      id: check
      src: bruk.shell
      input: {command: 'echo private-probe-text; test -f ready || { touch ready; exit 7; }'}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.exit_code == 0"}}
          target: reviews
        - target: wait
  wait:
    after:
      30ms: {target: probe}
  reviews:
    type: parallel
    states:
      ui:
        initial: ask
        states:
          ask:
            invoke:
              id: frontend
              src: bruk.gate
              input: {prompt: private-frontend-prompt}
              onDone: {target: done}
          done: {type: final}
      api:
        initial: ask
        states:
          ask:
            invoke:
              id: backend
              src: bruk.gate
              onDone: {target: done}
          done: {type: final}
    onDone: {target: finished}
  finished: {type: final}
"#,
        &store,
    );
    req.run_id = "log-parallel".into();
    let recording = record(&mut req);
    let telemetry = req.agent_modules.telemetry().unwrap();
    let records = capture_logs(|| {
        let mut gates = vec![];
        let (control, rx) = spawn(req, launch);
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                RunnerEvent::ApprovalRequested { gate_id, .. } => {
                    gates.push(gate_id);
                    if gates.len() == 2 {
                        for id in gates.iter().rev() {
                            assert!(control.resolve_gate(
                                id,
                                GateDecision::Approve {
                                    note: Some("private-review-note".into())
                                }
                            ));
                        }
                    }
                }
                RunnerEvent::RunFinished { status, .. } => {
                    assert_eq!(status, RunExecutionState::Succeeded);
                    break;
                }
                _ => {}
            }
        }
    });
    let mut normal = vec![];
    let mut lines = vec![];
    for (level, message) in &records {
        for secret in [
            "private-probe-text",
            "private-frontend-prompt",
            "private-review-note",
        ] {
            assert!(!message.contains(secret));
        }
        if message.contains("run_id=log-parallel ") && message.starts_with("workflow.machine.") {
            if *level <= log::Level::Info {
                normal.push(message.as_str());
            }
            lines.push(message.as_str());
        }
    }
    let trace = lines.join("\n");
    assert_eq!(normal.len(), 2, "{normal:?}");
    assert!(normal[0].contains("mode=start"));
    assert!(normal[1].contains("phase=Completed"));
    for expected in [
        "reason=start scope=/ active=[",
        "result=completed exit_code=7",
        "trigger=onDone to=[wait]",
        "workflow.machine.timer",
        "trigger=after/30ms to=[probe]",
        "trigger=onDone to=[reviews]",
        "path=reviews/ui/ask/frontend invoke=frontend",
        "path=reviews/api/ask/backend invoke=backend",
        "trigger=onDone to=[finished]",
    ] {
        assert!(trace.contains(expected), "Missing {expected} in {trace}");
    }
    let journals = store.0.lock().unwrap();
    let visits = journals
        .last()
        .unwrap()
        .checkpoint()
        .state()
        .snapshot
        .history();
    assert_eq!(visits.len(), 4);
    let spans = recording.spans();
    let selected = |op| {
        spans
            .iter()
            .filter(move |s| s.operation == op)
            .collect::<Vec<_>>()
    };
    let root = selected(Op::Run)[0];
    assert_eq!(root.outcome, End::Success);
    let (skipped, executed): (Vec<_>, Vec<_>) = selected(Op::Step)
        .into_iter()
        .partition(|s| s.outcome == End::Skipped);
    assert_eq!(skipped.len(), 2);
    assert_eq!(executed.len(), visits.len());
    for visit in visits {
        let id = telemetry.step_execution_id(&visit.work.id.attempt);
        assert_eq!(
            executed.iter().filter(|s| s.context.span_id == id).count(),
            1
        );
    }
    let attempts = selected(Op::Shell);
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].outcome, End::Failure);
    assert_eq!(attempts[0].fields.exit_code, Some(7));
    assert_eq!(attempts[1].outcome, End::Success);
    assert_eq!(attempts[1].fields.step_attempt, Some(2));
    assert_eq!(attempts[1].fields.step_execution_id, attempts[1].parent_id);
    assert!(root.fields.workflow_version.is_some());
    assert_eq!(
        attempts[1].fields.workflow_version,
        root.fields.workflow_version
    );
    assert_eq!(attempts[0].fields.step_id, attempts[1].fields.step_id);
    assert_ne!(attempts[0].context.span_id, attempts[1].context.span_id);
    assert_eq!(executed[1].fields.attempt, Some(2));
    let wait = selected(Op::MachineWait)[0];
    assert!(wait.end_ns > wait.start_ns);
    let lanes = selected(Op::Lane);
    assert_eq!(lanes.len(), 2);
    assert!(lanes[0].end_ns >= lanes[1].start_ns);
    assert_eq!(selected(Op::Approval).len(), 2);
    assert!(selected(Op::Gate).iter().all(|gate| {
        gate.fields
            .active_ns
            .is_some_and(|active| active < gate.end_ns - gate.start_ns)
    }));
    for span in &spans {
        assert_eq!(span.context.trace_id, root.context.trace_id);
        if let Some(id) = &span.parent_id {
            let parent = spans.iter().find(|s| s.context.span_id == *id).unwrap();
            assert!(parent.start_ns <= span.start_ns && span.end_ns <= parent.end_ns);
        }
    }
    assert!(!serde_json::to_string(&spans).unwrap().contains("private-"));
    assert_ne!(visits[0].work.id.attempt, visits[1].work.id.attempt);
    for visit in visits {
        let attempt = format!("attempt={}", visit.work.id.attempt);
        for kind in ["dispatch", "outcome", "transition"] {
            assert!(
                lines
                    .iter()
                    .any(|l| l.starts_with(&format!("workflow.machine.{kind} "))
                        && l.contains(&attempt)),
                "Missing {kind} for {attempt} in {trace}"
            );
        }
    }
}

#[test]
fn telemetry_keeps_gate_decisions_separate_from_terminal_status() {
    // Only the timeout case should race a deadline. A slow builder must
    // still let the other two cases answer or stop the gate.
    let workflow = r#"
id: test
initial: ask
states:
  ask:
    invoke:
      id: review
      src: bruk.gate
      onDone: {target: done}
  done: {type: final}
"#;
    let timed = workflow.replace(
        "src: bruk.gate",
        "src: bruk.gate\n      timeout: 300ms\n      onTimeout: {target: done}",
    );
    for expected in [End::Denied, End::Timeout, End::Cancelled] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Memory::default());
        let yaml = if expected == End::Timeout {
            &timed
        } else {
            workflow
        };
        let (mut request, launch) = launch_for(dir.path(), yaml, &store);
        let recording = record(&mut request);
        let (control, rx) = spawn(request, launch);
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                RunnerEvent::ApprovalRequested { gate_id, .. } => match expected {
                    End::Denied => assert!(control.resolve_gate(
                        &gate_id,
                        GateDecision::RequestChanges {
                            note: Some("private-approval".into())
                        }
                    )),
                    End::Cancelled => control.stop(),
                    _ => {}
                },
                RunnerEvent::RunFinished { .. } => break,
                _ => {}
            }
        }
        let spans = recording.spans();
        let outcome = |op| spans.iter().find(|s| s.operation == op).unwrap().outcome;
        assert_eq!(outcome(Op::Gate), expected);
        assert_eq!(outcome(Op::Step), expected);
        assert_eq!(
            outcome(Op::Run),
            if expected == End::Cancelled {
                End::Cancelled
            } else {
                End::Success
            }
        );
        assert!(
            !serde_json::to_string(&spans)
                .unwrap()
                .contains("private-approval")
        );
    }
}

#[test]
fn telemetry_records_failure_before_the_first_machine_step() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Memory::default());
    let (mut request, launch) = launch_for(
        dir.path(),
        "id: test\ninitial: done\nstates: {done: {type: final}}",
        &store,
    );
    let recording = record(&mut request);
    request.work_key = Some(factory_types::WorkKey::new(
        factory_types::ProjectSourceId::new("fixture"),
        factory_types::WorkKind::PullRequest,
        3,
    ));
    let events = launch_events(request, launch);
    assert!(matches!(
        events.last(),
        Some(RunnerEvent::RunFinished {
            status: RunExecutionState::Failed,
            ..
        })
    ));
    let spans = recording.spans();
    assert!(
        spans
            .iter()
            .any(|s| s.operation == Op::Checkout && s.outcome == End::Failure)
    );
    assert!(!spans.iter().any(|s| s.operation == Op::Step));
    assert_eq!(spans.last().unwrap().operation, Op::Run);
    assert_eq!(spans.last().unwrap().outcome, End::Failure);
}

#[test]
fn stop_saved_is_committed_once_and_legacy_journals_stay_unobserved() {
    let dir = tempfile::tempdir().unwrap();
    let store = Memory::default();
    let (mut req, launch) = launch_for(
        dir.path(),
        "id: test\ninitial: done\nstates: {done: {type: final}}",
        &Arc::new(Memory::default()),
    );
    let session =
        Session::start(launch.frozen, &launch.registry, &req.run_id, json!({}), 0).unwrap();
    let recording = record(&mut req);
    let t = req.agent_modules.telemetry().unwrap();
    t.remove("test");
    let mut trace = trace::Trace::start(&req, None);
    let mut host = HostState::default();
    assert!(trace.state.is_none());
    let legacy = Journal::start(&session, &host, &store, &[]).unwrap();
    let json = serde_json::to_string(&legacy).unwrap();
    assert!(!json.contains("\"trace\""));
    let legacy: Journal = serde_json::from_str(&json).unwrap();
    legacy.verify().unwrap();
    let active = t.record("test");
    trace.finish(End::Success);
    trace::Trace::start(&req, Some(&legacy)).finish(End::Success);
    assert!(active.records().is_empty() && recording.records().is_empty());
    let mut trace = trace::Trace::start(&req, None);
    host.trace = trace.state.clone();
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    journal
        .commit(&session, &host, Phase::Held, &store, &[])
        .unwrap();
    trace.suspend(End::Held);
    assert!(active.spans().iter().all(|s| s.operation != Op::Run));
    for _ in 0..2 {
        if journal.stop_held(&store, &[]).is_ok() {
            factory_runner_api::telemetry::stopped(&t, &journal);
        }
    }
    assert_eq!(
        active
            .spans()
            .iter()
            .filter(|s| s.operation == Op::Run && s.outcome == End::Cancelled)
            .count(),
        1
    );
    let original = active.spans().last().unwrap().context.trace_id.clone();
    req.run_id.push_str("-rerun");
    trace::Trace::start(&req, None).finish(End::Success);
    assert_ne!(original, active.spans().last().unwrap().context.trace_id);
}

#[test]
fn the_first_title_and_frozen_words_are_redacted_before_live_or_saved_display() {
    let yaml = r#"
id: test
initial: check
states:
  check:
    meta: {bruk: {name: Inspect PRIVATE_CANARY, story: {doing: checking PRIVATE_CANARY}}}
    invoke:
      id: check
      src: bruk.shell
      input: {command: 'echo checked'}
      onDone: {target: done}
  done: {type: final}
"#;
    for pause in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Memory::default());
        let (mut req, mut launch) = launch_for(dir.path(), yaml, &store);
        req.secret_resolver =
            Some(crate::tests::project_secret_resolver("KEY", "PRIVATE_CANARY").1);
        launch.task = "Issue title with PRIVATE_CANARY".into();
        if pause {
            let control = RunControlHandle::new();
            control.pause();
            let (_, rx) = launch::spawn_with_control(req, launch, control);
            let paused = rx.into_iter().collect::<Vec<_>>();
            assert!(matches!(
                paused.last(),
                Some(RunnerEvent::RunFinished {
                    status: RunExecutionState::Paused,
                    ..
                })
            ));
            assert!(
                !serde_json::to_string(&paused)
                    .unwrap()
                    .contains("PRIVATE_CANARY")
            );
            (req, launch) = launch_for(dir.path(), yaml, &store);
            req.secret_resolver =
                Some(crate::tests::project_secret_resolver("KEY", "PRIVATE_CANARY").1);
            launch.journal = Some(store.0.lock().unwrap().last().unwrap().clone());
        }
        let events = launch_events(req, launch);
        for observed in [&events, &*store.1.lock().unwrap()] {
            let view = run_view_from_history("app", "test", 1, observed);
            let task = view.facts.task.as_deref().unwrap();
            assert!(task.starts_with("Issue title with "));
            assert!(view.chart.is_some());
            assert!(
                !serde_json::to_string(observed)
                    .unwrap()
                    .contains("PRIVATE_CANARY")
            );
        }
    }
}

#[test]
fn live_gate_times_and_saved_observations_agree() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Memory::default());
    let (req, launch) = launch_for(
        dir.path(),
        r#"
id: test
initial: gate
states:
  gate:
    invoke: {id: confirm, src: bruk.gate, onDone: {target: done}}
  done: {type: final}
"#,
        &store,
    );
    let events = launch_events(req, launch);
    let persisted = store.1.lock().unwrap().clone();
    let view = run_view_from_history("app", "test", 1, &persisted);
    assert_eq!(
        view.facts,
        run_view_from_history("app", "test", 1, &events).facts
    );
    assert_eq!(view.facts.task.as_deref(), Some("original"));
    let attempt = &view.facts.tries[0];
    let description = factory_workflows::run_description::Description::from_view(&view);
    assert_eq!(description.visits[0].actor.as_deref(), Some("You"));
    assert_eq!(attempt.path.to_string(), "gate/confirm");
    assert_eq!(attempt.kind, "approval_gate");
    assert!(attempt.first_wait_ms.is_some() && attempt.ended_ms.is_some());
    assert_eq!(attempt.outcome, Some(RunStepStatus::Done));
    assert!(
        attempt
            .intervals
            .iter()
            .any(|i| i.wait == Some(factory_workflows::run_facts::WaitingFor::Review))
    );
    let original = &store
        .0
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .checkpoint()
        .host()
        .rows[&0]
        .attempt
        .clone();
    assert_eq!(&attempt.id, original);
}

#[test]
fn original_git_reviews_survive_a_later_edit_and_history_replay() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".gitignore"), "rt/\n").unwrap();
    fs::write(dir.path().join("file"), "base\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Reviewer"],
        &["config", "user.email", "review@example.invalid"],
        &["add", "."],
        &["commit", "-q", "--no-gpg-sign", "-m", "initial"],
    ] {
        run_git(dir.path(), args).unwrap();
    }
    let store = Arc::new(Memory::default());
    let (req, launch) = launch_for(
        dir.path(),
        r#"
id: test
initial: first
states:
  first:
    invoke: {id: change, src: bruk.shell, input: {command: 'echo first > file'}, onDone: {target: review}}
  review:
    invoke: {id: review, src: bruk.gate, onDone: {target: second}}
  second:
    invoke: {id: revise, src: bruk.shell, input: {command: 'echo second > file'}, onDone: {target: last}}
  last:
    invoke: {id: signoff, src: bruk.gate, onDone: {target: done}}
  done: {type: final}
"#,
        &store,
    );
    let events = launch_events(req, launch);
    let gates: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let RunnerEvent::ApprovalRequested { gate_id, .. } = e {
                Some(gate_id)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(gates.len(), 2);
    let live = run_view_from_history("app", "test", 1, &events);
    let rebuilt = run_view_from_history("app", "test", 1, store.1.lock().unwrap().iter());
    let changes = &rebuilt.facts.changes;
    assert_eq!(changes, &live.facts.changes);
    let initial = &changes.gates[gates[0]].files[0];
    let final_ = &changes.gates[gates[1]].files[0];
    assert_ne!(initial.file.version, final_.file.version);
    assert_eq!(changes.patches[&initial.file.version][1].text, "first\n");
    assert_eq!(changes.patches[&final_.file.version][1].text, "second\n");
    assert_eq!(changes.latest.as_ref().unwrap().files[0], *final_);
    assert_eq!(final_.contributors.len(), 2);
    assert_eq!(final_.last, [rebuilt.facts.tries[2].id.clone()]);
}

#[test]
fn a_reissued_legacy_gate_keeps_its_identity_and_never_refreshes_its_proof() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = r#"
id: test
initial: gate
states:
  gate:
    invoke: {id: review, src: bruk.gate, onDone: {target: done}}
  done: {type: final}
"#;
    let store = Arc::new(Memory::default());
    let (req, launch) = launch_for(dir.path(), yaml, &store);
    let (control, rx) = spawn(req, launch);
    let gate = loop {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } =
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        {
            control.pause();
            break gate_id;
        }
    };
    assert!(matches!(
        rx.into_iter().last(),
        Some(RunnerEvent::RunFinished {
            status: RunExecutionState::Paused,
            ..
        })
    ));
    // An earlier release stored the waiting row and its occurrence,
    // without a record of the exact files at the review boundary.
    let mut journal = store.0.lock().unwrap().last().unwrap().clone();
    let session = journal.checkpoint().restore(&Registry::default()).unwrap();
    let mut host = journal.checkpoint().host().clone();
    assert!(host.review_seals.remove(&gate).is_some());
    journal
        .commit(&session, &host, Phase::Paused, store.as_ref(), &[])
        .unwrap();
    let (req, mut launch) = launch_for(dir.path(), yaml, &store);
    launch.journal = Some(journal);
    let (control, rx) = spawn(req, launch);
    loop {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } =
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        {
            assert_eq!(gate, gate_id);
            break;
        }
    }
    assert_eq!(
        control.submit_review(&gate, None, GateDecision::Approve { note: None }),
        Err(ReviewFailure::Unavailable)
    );
    assert!(!control.resolve_gate(&gate, GateDecision::Approve { note: None }));
    assert_eq!(
        control.submit_review(&gate, None, GateDecision::RequestChanges { note: None }),
        Ok(())
    );
    assert!(matches!(
        rx.into_iter().last(),
        Some(RunnerEvent::RunFinished {
            status: RunExecutionState::Succeeded,
            ..
        })
    ));
    assert!(
        store
            .0
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .checkpoint()
            .host()
            .review_seals
            .is_empty()
    );
}

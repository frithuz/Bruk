use super::*;
use factory_module_api::definitions::DefinitionBundle;
use factory_workflows::{catalog::Catalog, registry::Registry};

#[derive(Default)]
struct Memory(Mutex<Vec<Journal>>);
impl Store for Memory {
    fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String> {
        journal.verify()?;
        for event in events {
            RunnerEvent::from_history_json(event).unwrap();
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
    let (tx, events) = mpsc::channel();
    let (live, rx) = mpsc::channel();
    let env = StepEnv {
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
    let mut d = Driver {
        env,
        session,
        host,
        journal,
        store: &store,
        events,
        live: &live,
        batch: vec![],
        running: Default::default(),
        started: Instant::now(),
        start_ms: 0,
        held: None,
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
    let request = crate::tests::tool_only_request(dir.path(), vec![], dir.path().join("rt"));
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
    let request =
        crate::tests::tool_only_request(&dir.path().join("missing"), vec![], dir.path().join("rt"));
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
        factory_workflows::execution::VisitResult::Failed(_)
    ));
}

#[test]
fn pause_queues_a_real_gate_answer_until_unpaused() {
    let dir = tempfile::tempdir().unwrap();
    let request = crate::tests::tool_only_request(dir.path(), vec![], dir.path().join("rt"));
    let (session, held) = controlled(
        request,
        Registry::default(),
        r#"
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
"#,
        |control, rx| {
            while let Ok(event) = rx.recv_timeout(Duration::from_secs(3)) {
                if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
                    control.set_paused(true);
                    assert!(control.resolve_gate(
                        &gate_id,
                        GateDecision::RequestChanges {
                            note: Some("revise".into())
                        }
                    ));
                    std::thread::sleep(Duration::from_millis(75));
                    let ran = dir.path().join("record").exists();
                    control.set_paused(false);
                    assert!(!ran);
                    return;
                }
            }
            control.stop();
            panic!("Missing gate")
        },
    );
    assert!(held.is_none());
    assert_eq!(session.execution.status(), Status::Done);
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
        let request = crate::tests::tool_only_request(dir.path(), vec![], dir.path().join("rt"));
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
        let request = crate::tests::tool_only_request(dir.path(), vec![], dir.path().join("rt"));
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

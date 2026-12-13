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
    let (live, _rx) = mpsc::channel();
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
    d.drive().unwrap();
    assert!(d.held.is_none(), "{:?}", d.held);
    d.session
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

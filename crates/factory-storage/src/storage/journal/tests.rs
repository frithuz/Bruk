use super::*;
use factory_module_api::definitions::DefinitionBundle;
use factory_workflow_runtime::{
    checkpoint::HostState,
    journal::{Destination, Phase},
    session::Session,
};
use factory_workflows::{GateAnswer, catalog::Catalog, machine::Event, registry::Registry};
use serde_json::json;

fn launch() -> Session {
    let defs = DefinitionBundle::new().with_workflow(
        "review",
        r#"
id: review
initial: lanes
states:
  lanes:
    type: parallel
    states:
      post:
        initial: start
        states:
          start:
            invoke:
              id: comment
              src: bruk.comment
              input: {body: Reviewed}
              onDone: {target: end}
          end: {type: final}
      confirm:
        initial: start
        states:
          start:
            invoke:
              id: approve
              src: bruk.gate
              onDone: {target: end}
          end: {type: final}
    onDone: {target: merge}
  merge:
    invoke:
      id: apply
      src: bruk.merge
      input: {block: lanes, lanes: [post]}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    let catalog = Catalog::load(None, &defs, &[], Registry::default());
    let frozen = catalog.freeze("review").unwrap();
    Session::start(frozen, &catalog.registry, "run", json!({}), 0).unwrap()
}

fn events(event: &str) -> Vec<String> {
    vec![json!({"event":event}).to_string()]
}

#[test]
fn only_settled_attempts_can_pause_and_the_pause_can_take_an_answer_or_stop() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db
        .register_project("api", "/work/api", "main", "")
        .unwrap()
        .id;
    let store = JournalStore::new(Arc::new(Mutex::new(db)), project);
    let read = || {
        ProjectDatabase::open(&path)
            .unwrap()
            .workflow_journal(project, "run")
            .unwrap()
            .unwrap()
    };
    let session = launch();
    let mut host = HostState::default();
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    let post = session
        .execution
        .pending()
        .iter()
        .find(|w| w.src == "bruk.comment")
        .unwrap();
    let gate = session
        .execution
        .pending()
        .iter()
        .find_map(|w| w.gate_id())
        .unwrap();
    journal
        .dispatch(
            &session,
            &host,
            &post.id,
            Destination::local(post).unwrap(),
            &store,
            &[],
        )
        .unwrap();
    assert!(
        journal
            .commit(&session, &host, Phase::Paused, &store, &[])
            .is_err()
    );
    assert_eq!(read().issued().len(), 1);
    journal.undispatched(&post.id);
    host.buffered
        .push((post.id.clone(), Ok(json!({"exit_code":0}))));
    journal
        .commit(&session, &host, Phase::Paused, &store, &events("paused"))
        .unwrap();
    let mut reopened = read();
    assert_eq!(reopened.phase(), Phase::Paused);
    assert_eq!(reopened.checkpoint().host(), &host);
    assert!(
        reopened
            .dispatch(
                &session,
                &host,
                &post.id,
                Destination::local(post).unwrap(),
                &store,
                &[]
            )
            .is_err()
    );
    let answer = GateAnswer::Approve { note: None };
    let answered = reopened.answering(&gate, &answer).unwrap();
    store.commit(&answered, &[]).unwrap();
    assert_eq!(read().checkpoint().host().gate_answers[&gate], answer);
    read().stop_held(&store, &events("stopped")).unwrap();
    assert_eq!(read().phase(), Phase::Stopped);
}

#[test]
fn events_and_results_commit_once_even_when_an_event_write_fails() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db
        .register_project("api", "/work/api", "main", "")
        .unwrap()
        .id;
    let store = JournalStore::new(Arc::new(Mutex::new(db)), project);
    let read = || {
        ProjectDatabase::open(&path)
            .unwrap()
            .workflow_journal(project, "run")
            .unwrap()
            .unwrap()
    };
    let mut session = launch();
    let mut host = HostState::default();
    let mut journal = Journal::start(&session, &host, &store, &events("started")).unwrap();
    let mut stale = read();
    assert!(stale.issued().is_empty());
    let comment = session
        .execution
        .pending()
        .iter()
        .find(|w| w.src == "bruk.comment")
        .unwrap()
        .clone();
    let gate = session
        .execution
        .pending()
        .iter()
        .find(|w| w.src == "bruk.gate")
        .unwrap()
        .clone();
    host.row(&comment.id);
    let target = Destination::new("source", "sensitive-account", "private-target").unwrap();
    let operation = journal
        .dispatch(&session, &host, &comment.id, target.clone(), &store, &[])
        .unwrap();
    assert!(
        stale
            .dispatch(
                &session,
                &host,
                &comment.id,
                target.clone(),
                &store,
                &events("duplicate")
            )
            .is_err()
    );
    let pending = read();
    assert_eq!(pending.issued()[0].operation_id(), operation);
    let data = serde_json::to_string(&pending).unwrap();
    assert!(!data.contains("sensitive-account") && !data.contains("private-target"));
    assert!(
        journal
            .dispatch(&session, &host, &comment.id, target, &store, &[])
            .is_err()
    );

    host.row(&gate.id);
    journal
        .dispatch(
            &session,
            &host,
            &gate.id,
            Destination::local(&gate).unwrap(),
            &store,
            &[],
        )
        .unwrap();
    assert_eq!(read().issued().len(), 2);
    let answer = GateAnswer::Approve { note: None };
    let key = gate.gate_id().unwrap();
    host.gate_answers.insert(key.clone(), answer.clone());
    session
        .apply(gate.answer_gate(&key, &answer, &[]).unwrap())
        .unwrap();
    host.elapsed_ms = 52;
    host.usage.tokens = 16;
    journal
        .commit(&session, &host, Phase::Running, &store, &events("answered"))
        .unwrap();
    let saved = read();
    assert_eq!(saved.checkpoint().host(), &host);
    assert_eq!(saved.issued().len(), 1);
    let mut session = saved.checkpoint().restore(&Registry::default()).unwrap();
    assert_eq!(session.execution.pending(), std::slice::from_ref(&comment));
    session
        .apply(Event::Completed(comment.id, json!({"exit_code":0})))
        .unwrap();
    let merge = session.execution.pending()[0].clone();
    let db = ProjectDatabase::open(&path).unwrap();
    db.conn
        .execute_batch(
            "CREATE TRIGGER fail_event BEFORE INSERT ON run_events
        BEGIN SELECT RAISE(ABORT, 'test interruption'); END",
        )
        .unwrap();
    assert!(
        journal
            .commit(&session, &host, Phase::Running, &store, &events("posted"))
            .is_err()
    );
    assert_eq!(read().revision(), saved.revision());
    assert_eq!(read().issued()[0].operation_id(), operation);
    assert!(
        journal
            .dispatch(
                &session,
                &host,
                &merge.id,
                Destination::local(&merge).unwrap(),
                &store,
                &[]
            )
            .is_err()
    );
    assert_eq!(db.list_run_events("run").unwrap().len(), 2);
    db.conn.execute_batch("DROP TRIGGER fail_event").unwrap();

    journal
        .commit(&session, &host, Phase::Running, &store, &events("posted"))
        .unwrap();
    let saved = read();
    assert!(saved.issued().is_empty());
    let mut session = saved.checkpoint().restore(&Registry::default()).unwrap();
    assert_eq!(session.execution.pending(), std::slice::from_ref(&merge));
    journal
        .dispatch(
            &session,
            &host,
            &merge.id,
            Destination::local(&merge).unwrap(),
            &store,
            &[],
        )
        .unwrap();
    assert_eq!(read().issued()[0].work, merge.id);
    assert_eq!(
        db.unfinished_workflow_runs().unwrap(),
        [(project, "run".into())]
    );
    session
        .apply(Event::Completed(merge.id, json!({"status":"merged"})))
        .unwrap();
    journal
        .commit(&session, &host, Phase::Completed, &store, &events("merged"))
        .unwrap();
    assert!(db.unfinished_workflow_runs().unwrap().is_empty());
    assert!(read().issued().is_empty());
    db.append_run_events("run", project, 0, &events("merged"))
        .unwrap();
    assert_eq!(db.delete_unrecorded_run_events(&["run".into()]).unwrap(), 0);
    let history = db.list_run_events("run").unwrap();
    let expected = ["started", "answered", "posted", "merged"];
    assert_eq!(history.len(), expected.len());
    for (i, event) in history.iter().enumerate() {
        assert_eq!(event.seq, i as u64 + 1);
        assert_eq!(event.event_json, events(expected[i])[0]);
    }
}

#[test]
fn retries_are_new_attempts_and_corruption_cannot_turn_uncertainty_into_permission() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = db
        .register_project("api", "/work/api", "main", "")
        .unwrap()
        .id;
    let store = JournalStore::new(Arc::new(Mutex::new(db)), project);
    let mut session = launch();
    let host = HostState::default();
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    let job = session.execution.pending()[0].clone();
    let destination = Destination::local(&job).unwrap();
    let old = journal
        .dispatch(&session, &host, &job.id, destination.clone(), &store, &[])
        .unwrap();
    let fresh = session.execution.reissue(&job.id).unwrap();
    journal
        .commit(&session, &host, Phase::Running, &store, &[])
        .unwrap();
    let new = journal
        .dispatch(&session, &host, &fresh, destination, &store, &[])
        .unwrap();
    assert_ne!(old, new);
    assert!(session.apply(Event::Completed(job.id, json!({}))).is_err());
    let db = store.db.lock().unwrap();
    db.conn
        .execute_batch(
            "UPDATE workflow_journals SET state_json=json_set(state_json,'$.issued',json('[]'))",
        )
        .unwrap();
    assert!(db.workflow_journal(project, "run").is_err());
    assert_eq!(
        db.unfinished_workflow_runs().unwrap(),
        [(project, "run".into())]
    );
}

fn initial_run(project: ProjectId) -> PersistedWorkflowRun {
    PersistedWorkflowRun {
        id: "run".into(),
        project_id: project,
        project_name: "api".into(),
        workflow_id: "review".into(),
        workflow_name: "Review".into(),
        run_number: 2,
        status: factory_workflows::RunExecutionState::Running,
        provider: "Claude".into(),
        work_key: None,
        branch_name: String::new(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 0,
        summary: String::new(),
        view: factory_workflows::WorkflowRunViewData::empty("api", "Review"),
        started_at: 300,
        finished_at: None,
    }
}

#[test]
fn initial_view_and_first_event_are_in_the_same_transaction_as_the_definition() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = db
        .register_project("api", "/work/api", "main", "")
        .unwrap()
        .id;
    let run = initial_run(project);
    let store = JournalStore::new(Arc::new(Mutex::new(db)), project).with_initial(run);
    let session = launch();
    let start = || Journal::start(&session, &HostState::default(), &store, &events("started"));
    store
        .db
        .lock()
        .unwrap()
        .conn
        .execute_batch(
            "CREATE TRIGGER fail_event BEFORE INSERT ON run_events
        BEGIN SELECT RAISE(ABORT, 'test interruption'); END",
        )
        .unwrap();
    assert!(start().is_err());
    {
        let db = store.db.lock().unwrap();
        assert!(db.list_all_workflow_runs().unwrap().is_empty());
        assert!(db.unfinished_workflow_runs().unwrap().is_empty());
        db.conn.execute_batch("DROP TRIGGER fail_event").unwrap();
    }
    start().unwrap();
    assert!(start().is_err());
    let db = store.db.lock().unwrap();
    assert_eq!(
        db.get_workflow_run_by_id("run")
            .unwrap()
            .unwrap()
            .run_number,
        2
    );
    assert_eq!(db.list_run_events("run").unwrap().len(), 1);
    assert!(db.workflow_journal(project, "run").unwrap().is_some());
    db.delete_project(project).unwrap();
    assert!(db.unfinished_workflow_runs().unwrap().is_empty());
}

#[test]
fn sealed_checkpoints_retain_the_workspace_until_the_view_is_reconciled() {
    use factory_workflows::RunExecutionState as State;
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = db
        .register_project("api", "/work/api", "main", "")
        .unwrap()
        .id;
    let store =
        JournalStore::new(Arc::new(Mutex::new(db)), project).with_initial(initial_run(project));
    let mut journal =
        Journal::start(&launch(), &HostState::default(), &store, &events("started")).unwrap();
    journal
        .stop_interrupted(&store, &events("stopped"))
        .unwrap();
    let db = store.db.lock().unwrap();
    let candidate = [(project, "run".to_string())];
    assert_eq!(db.workflow_journal_candidates().unwrap(), candidate);
    assert!(db.unfinished_workflow_runs().unwrap().is_empty());

    let mut view = initial_run(project);
    view.status = State::Interrupted;
    db.save_workflow_run(&view).unwrap();
    let mut stop = view.clone();
    stop.status = State::Stopped;
    let attempt = |revision| db.stop_unreadable_run(&stop, revision, &events("manual stop")[0]);
    let revision = journal.revision();
    assert!(
        attempt(revision).is_err(),
        "a readable terminal result must win"
    );
    db.conn
        .execute_batch("UPDATE workflow_journals SET state_json='broken'")
        .unwrap();
    assert_eq!(db.workflow_journal_candidates().unwrap(), candidate);
    assert!(attempt(revision - 1).is_err());

    // A concurrent reconciliation can change the view alone.
    for state in [State::Succeeded, State::Failed, State::Stopped] {
        view.status = state;
        db.save_workflow_run(&view).unwrap();
        assert!(attempt(revision).is_err());
        assert!(db.workflow_journal_candidates().unwrap().is_empty());
    }
    view.status = State::Interrupted;
    db.save_workflow_run(&view).unwrap();
    attempt(revision).unwrap();
    assert!(attempt(revision).is_err());
    assert!(db.workflow_journal_candidates().unwrap().is_empty());
    assert_eq!(db.list_run_events("run").unwrap().len(), 3);
}

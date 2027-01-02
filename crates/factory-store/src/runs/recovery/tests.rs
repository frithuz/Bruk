use super::*;
use crate::state::{AppState, PathLookup};
use factory_config::{HomeEnvironment, profile::Launch};
use factory_module_api::definitions::DefinitionBundle;
use factory_storage::JournalStore;
use factory_types::{ProjectSourceId, WorkKey, WorkKind};
use factory_workflow_runtime::{checkpoint::HostState, journal::Destination, session::Session};
use factory_workflows::{WorkflowRunViewData, catalog::Catalog, registry::Registry};
use serde_json::json;
use std::{fs, path::Path, process::Command, sync::Mutex};

fn release(root: &Path) -> Result<Launch, factory_config::HomeError> {
    Launch::isolated_release(HomeEnvironment {
        env_override: Some(root.to_owned()),
        default_root: root.join("unused"),
        locator_path: root.parent().unwrap().join("support/Bruk/location"),
        cache_dir: root.join("unused-cache"),
    })
}

/// Launched explicitly by the fixture below. A regression would reach real startup recovery.
#[test]
fn other_desktop_tries_to_open_the_live_run() {
    let Some(root) = std::env::var_os("BRUK_TEST_OCCUPIED_FOLDER") else {
        return;
    };
    match release(Path::new(&root)) {
        Ok(launch) => {
            let runtime = nsh_core::element::Runtime::default();
            let _entered = runtime.enter();
            let _state = AppState::from_launch(
                launch,
                PathLookup::ExplicitPath(Default::default()),
                Arc::new(factory_secrets::MemoryStore::new()),
            );
            panic!("another desktop reached recovery");
        }
        Err(error) => {
            assert!(error.to_string().contains("Another Bruk window"), "{error}");
            eprintln!("occupied folder refused before recovery");
        }
    }
}

fn publish_run(
    project_id: factory_types::ProjectId,
    host: &HostState,
) -> (PersistedWorkflowRun, Session) {
    let run = PersistedWorkflowRun {
        id: "recovery-test-17".into(),
        project_id,
        project_name: "app".into(),
        workflow_id: "publish".into(),
        workflow_name: "Publish".into(),
        run_number: 17,
        status: RunExecutionState::Running,
        provider: "local".into(),
        work_key: host.work_key.clone(),
        branch_name: String::new(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 0,
        summary: String::new(),
        view: WorkflowRunViewData::empty("app", "Publish"),
        started_at: 5,
        finished_at: None,
    };
    let definitions=DefinitionBundle::new().with_workflow("publish","id: publish\ninitial: report\nstates: {report: {invoke: {id: post, src: bruk.comment, input: {body: Done}}}}");
    let catalog = Catalog::load(None, &definitions, &[], Registry::default());
    let session = Session::start(
        catalog.freeze("publish").unwrap(),
        &catalog.registry,
        run.id.clone(),
        json!({}),
        0,
    )
    .unwrap();
    (run, session)
}

fn stopped(elapsed_ms: u64) -> String {
    RunnerEvent::RunFinished {
        workflow_started: false,
        failed_step_index: None,
        status: RunExecutionState::Stopped,
        total_duration_ms: elapsed_ms,
        total_tokens: 0,
        total_cost_micros: 0,
        cost_is_estimate: false,
        estimated_cost_micros: 0,
        cost_unreported: false,
        summary: "Stopped".into(),
        error: None,
    }
    .to_history_json()
    .unwrap()
}

#[test]
fn repeated_discovery_neither_consumes_a_receipt_nor_releases_a_work_item() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("Release");
    let launch = release(&root).unwrap();
    let profile = launch.profile().unwrap();
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let project = db.register_project("app", temp.path(), "main", "").unwrap();
    let mut host = HostState {
        work_key: Some(WorkKey::new(
            ProjectSourceId::new("tracker"),
            WorkKind::Issue,
            123,
        )),
        elapsed_ms: 64_999,
        ..Default::default()
    };
    let (run, session) = publish_run(project.id, &host);
    let store = JournalStore::new(Arc::new(Mutex::new(db)), project.id).with_initial(run.clone());
    let workspace = profile.home().run_dir(&run.id);
    let worktree = workspace.join("worktree");
    fs::create_dir_all(&worktree).unwrap();
    fs::write(worktree.join("unsaved.txt"), b"parent work").unwrap();
    let worker = fs::File::create(workspace.join(".worker.lock")).unwrap();
    worker.try_lock().unwrap();
    let started = RunnerEvent::RunStarted {
        run_id: run.id.clone(),
        run_number: run.run_number,
        branch_name: "main".into(),
        worktree_path: worktree.clone(),
        is_isolated_worktree: true,
        steps: Vec::new(),
    }
    .to_history_json()
    .unwrap();
    let mut journal = Journal::start(&session, &host, &store, &[started]).unwrap();
    let job = &session.execution.pending()[0];
    host.row(&job.id);
    let operation = journal
        .dispatch(
            &session,
            &host,
            &job.id,
            Destination::new("tracker", "connection", "123").unwrap(),
            &store,
            &[],
        )
        .unwrap();
    let reader = ProjectDatabase::open_profile(profile).unwrap();
    let history = reader.list_run_events(&run.id).unwrap();
    assert_eq!(history.len(), 1);
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "runs::recovery::tests::other_desktop_tries_to_open_the_live_run",
            "--nocapture",
        ])
        .env("BRUK_TEST_OCCUPIED_FOLDER", &root)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&child.stderr);
    assert!(
        child.status.success() && stderr.contains("occupied folder refused"),
        "{stderr}"
    );
    let live = reader.get_workflow_run_by_id(&run.id).unwrap().unwrap();
    assert_eq!(live.status, RunExecutionState::Running);
    let saved = reader
        .workflow_journal(project.id, &run.id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.revision(), journal.revision());
    assert_eq!(saved.issued()[0].operation_id(), operation);
    assert_eq!(reader.list_run_events(&run.id).unwrap(), history);
    assert_eq!(
        fs::read(worktree.join("unsaved.txt")).unwrap(),
        b"parent work"
    );
    drop((reader, worker, store, launch));

    // A genuine restart still discovers the interrupted run with its original operation.
    let launch = release(&root).unwrap();
    let profile = launch.profile().unwrap();
    for _ in 0..2 {
        let db = Arc::new(Mutex::new(ProjectDatabase::open_profile(profile).unwrap()));
        let held = HeldRuns::load(Some(&db));
        assert!(held.runs.is_empty() && held.failed.is_empty());
        assert_eq!(held.interrupted.len(), 1);
        let item = &held.interrupted[&run.id];
        assert!(item.error.is_none());
        assert_eq!(item.saved.status, RunExecutionState::Interrupted);
        assert_eq!(item.saved.work_key, host.work_key);
        // This journal has only a RunStarted event. The checkpoint
        // still knows how much time elapsed before the interruption.
        assert_eq!(item.saved.duration_ms, host.elapsed_ms);
        assert_eq!(item.saved.view.total_elapsed, "1:04");
        assert_eq!(
            item.journal.as_ref().unwrap().revision(),
            journal.revision()
        );
        assert_eq!(
            item.journal.as_ref().unwrap().issued()[0].operation_id(),
            operation
        );
    }
    let db = Arc::new(Mutex::new(ProjectDatabase::open_profile(profile).unwrap()));
    let store = JournalStore::new(Arc::clone(&db), project.id);
    // A previous release recorded the finish event and its receipt time.
    journal
        .stop_interrupted(&store, &[stopped(host.elapsed_ms)])
        .unwrap();
    let held = HeldRuns::load(Some(&db));
    assert!(held.interrupted.is_empty());
    let saved = db
        .lock()
        .unwrap()
        .get_workflow_run_by_id(&run.id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.status, RunExecutionState::Stopped);
    assert_eq!(saved.view.total_elapsed, "1:04");
    let receipt = db
        .lock()
        .unwrap()
        .list_run_events(&run.id)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(saved.finished_at, Some(receipt.at_ms.div_euclid(1000)));
}

#[test]
fn a_stop_without_an_end_event_keeps_its_date_unknown() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = db.register_project("app", "/work/app", "main", "").unwrap();
    let db = Arc::new(Mutex::new(db));
    let host = HostState::default();
    let (run, session) = publish_run(project.id, &host);
    let store = JournalStore::new(db.clone(), project.id).with_initial(run.clone());
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    journal.stop_interrupted(&store, &[]).unwrap();
    HeldRuns::load(Some(&db));
    let saved = db
        .lock()
        .unwrap()
        .get_workflow_run_by_id(&run.id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.status, RunExecutionState::Stopped);
    assert_eq!(saved.finished_at, None);
}

#[test]
fn recovery_counts_retention_from_the_recorded_stop_after_a_long_interruption() {
    use factory_workflow_runtime::journal::Store;
    use factory_workflows::{
        output::{State, Stream, Writer},
        run_facts::{Moment, RunFact},
        transcript::EntryId,
    };
    const DAY: i64 = 86_400;
    let tmp = tempfile::tempdir().unwrap();
    let db = ProjectDatabase::open(tmp.path().join("runs.db")).unwrap();
    let checkout = tmp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let project = db.register_project("app", checkout, "main", "").unwrap();
    let db = Arc::new(Mutex::new(db));
    let host = HostState {
        elapsed_ms: 5_000,
        ..Default::default()
    };
    let (run, session) = publish_run(project.id, &host);
    let store = JournalStore::new(db.clone(), project.id).with_initial(run.clone());
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    let entry = EntryId::new_v4();
    let sink = store.output(&run.id).unwrap();
    let id = run.id.clone();
    let mut writer = Writer::new(entry, Default::default(), move |chunk| {
        sink.write(&id, chunk).unwrap()
    });
    writer.push(Stream::Stdout, "retained");
    let recorded = |fact| {
        RunnerEvent::Recorded {
            fact: Box::new(fact),
        }
        .to_history_json()
        .unwrap()
    };
    let result = recorded(RunFact::OutputV1 {
        seal: writer.finish(true),
    });
    let end = run.started_at + 40 * DAY;
    let boundary = recorded(RunFact::SegmentEndV1 {
        failure: None,
        at: Moment {
            unix_ms: end * 1000 + 999,
            segment: 2,
            tick_ms: 0,
        },
        status: RunExecutionState::Stopped,
    });
    // The journal committed before the desktop saved the final run.
    journal
        .stop_interrupted(&store, &[result, boundary, stopped(host.elapsed_ms)])
        .unwrap();
    HeldRuns::load(Some(&db));
    let db = db.lock().unwrap();
    let saved = db.get_workflow_run_by_id(&run.id).unwrap().unwrap();
    assert_eq!(saved.finished_at, Some(end));
    assert_eq!(db.sweep_tool_output(end + 30 * DAY - 1).unwrap(), 0);
    let output = db.tool_output(project.id, &run.id, entry, None);
    assert_eq!(output.state, State::Complete);
    assert_eq!(output.parts[0].text, "retained");
    assert_eq!(db.sweep_tool_output(end + 30 * DAY).unwrap(), 1);
    assert_eq!(
        db.tool_output(project.id, &run.id, entry, None).state,
        State::Expired { days: 30 }
    );
}

#[test]
fn confirmed_change_survives_an_exit_before_resume_and_rejects_stale_writers() {
    use factory_workflows::{
        StepAgent,
        run_accounts::{RunAccount, RunAccounts},
    };
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("runs.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.register_project("app", temp.path(), "main", "").unwrap();
    let provider = factory_types::default_provider();
    let original = RunAccount {
        id: "claude".into(),
        name: "Personal".into(),
    };
    let work = RunAccount {
        id: "claude:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        name: "Work".into(),
    };
    let mut accounts = RunAccounts {
        default_provider: provider.clone(),
        automatic: true,
        agent_defaults: Default::default(),
        model_override: None,
        agents: vec![StepAgent {
            provider: provider.clone(),
            model: None,
        }],
        original: [(provider.clone(), original.clone())].into(),
        changes: vec![],
        dispatches: vec![],
    };
    accounts.dispatched(0, "previous", &provider).unwrap();
    let host = HostState {
        accounts: Some(accounts),
        working_dir: temp.path().into(),
        task: "Check".into(),
        ..Default::default()
    };
    let mut view = WorkflowRunViewData::empty("app", "Check");
    view.accounts = host.accounts.clone();
    view.execution_state = RunExecutionState::Paused;
    let mut run = PersistedWorkflowRun {
        id: "held".into(),
        project_id: project.id,
        project_name: "app".into(),
        workflow_id: "check".into(),
        workflow_name: "Check".into(),
        run_number: 1,
        status: RunExecutionState::Paused,
        provider: "Claude".into(),
        work_key: None,
        branch_name: "main".into(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 0,
        summary: String::new(),
        view,
        started_at: 1,
        finished_at: None,
    };
    let store = JournalStore::new(Arc::new(Mutex::new(db)), project.id).with_initial(run.clone());
    let definitions = DefinitionBundle::new().with_workflow("check", "id: check\ninitial: review\nstates: {review: {invoke: {id: approve, src: bruk.gate, input: {prompt: Review}}}}");
    let catalog = Catalog::load(None, &definitions, &[], Registry::default());
    let session = Session::start(
        catalog.freeze("check").unwrap(),
        &catalog.registry,
        run.id.clone(),
        json!({}),
        0,
    )
    .unwrap();
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    journal
        .commit(&session, &host, Phase::Paused, &store, &[])
        .unwrap();
    drop(store);
    let read = || ProjectDatabase::open(&path).unwrap();
    let db = read();
    let held = paused_record(&db, &run).unwrap();
    let load = |db: &ProjectDatabase| db.workflow_journal(project.id, &run.id).unwrap().unwrap();
    let changed = load(&db)
        .changing_account(&catalog.registry, &provider, work.clone())
        .unwrap();
    // A cancelled confirmation has no observable effect.
    assert_eq!(load(&db).revision(), journal.revision());
    run.view.accounts = changed.checkpoint().host().accounts.clone();
    db.save_held_account_change(&run, &held.record, &changed)
        .unwrap();
    assert!(
        db.save_held_account_change(&run, &held.record, &changed)
            .is_err()
    );
    drop(db);
    let db = read();
    let reopened = load(&db);
    let saved = db.get_workflow_run_by_id(&run.id).unwrap().unwrap();
    assert_eq!(saved.view.accounts, reopened.checkpoint().host().accounts);
    let accounts = saved.view.accounts.as_ref().unwrap();
    assert_eq!(accounts.dispatches[0].account, original);
    assert_eq!(accounts.selected(&provider), Some(&work));
    assert_eq!(reopened.checkpoint().host().working_dir, temp.path());
    assert_eq!(reopened.phase(), Phase::Paused);
    assert_eq!(
        reopened
            .checkpoint()
            .restore(&catalog.registry)
            .unwrap()
            .execution
            .pending(),
        session.execution.pending()
    );
    assert!(db.list_run_events(&run.id).unwrap().is_empty());
}

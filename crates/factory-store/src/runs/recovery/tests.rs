use super::*;
use factory_module_api::definitions::DefinitionBundle;
use factory_storage::JournalStore;
use factory_types::{ProjectSourceId, WorkKey, WorkKind};
use factory_workflow_runtime::{checkpoint::HostState, journal::Destination, session::Session};
use factory_workflows::{WorkflowRunViewData, catalog::Catalog, registry::Registry};
use serde_json::json;
use std::sync::Mutex;

#[test]
fn repeated_discovery_neither_consumes_a_receipt_nor_releases_a_work_item() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.register_project("app", temp.path(), "main", "").unwrap();
    let mut host = HostState {
        work_key: Some(WorkKey::new(
            ProjectSourceId::new("tracker"),
            WorkKind::Issue,
            123,
        )),
        elapsed_ms: 44,
        ..Default::default()
    };
    let run = PersistedWorkflowRun {
        id: "recovery-test-17".into(),
        project_id: project.id,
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
    let store = JournalStore::new(Arc::new(Mutex::new(db)), project.id).with_initial(run.clone());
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
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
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
    for _ in 0..2 {
        let db = Arc::new(Mutex::new(ProjectDatabase::open(&path).unwrap()));
        let held = HeldRuns::load(Some(&db));
        assert!(held.runs.is_empty() && held.failed.is_empty());
        assert_eq!(held.interrupted.len(), 1);
        let item = &held.interrupted[&run.id];
        assert!(item.error.is_none());
        assert_eq!(item.saved.status, RunExecutionState::Interrupted);
        assert_eq!(item.saved.work_key, host.work_key);
        assert_eq!(item.saved.duration_ms, 44);
        assert_eq!(
            item.journal.as_ref().unwrap().revision(),
            journal.revision()
        );
        assert_eq!(
            item.journal.as_ref().unwrap().issued()[0].operation_id(),
            operation
        );
    }
    journal.stop_interrupted(&store, &[]).unwrap();
    let db = Arc::new(Mutex::new(ProjectDatabase::open(path).unwrap()));
    let held = HeldRuns::load(Some(&db));
    assert!(held.interrupted.is_empty());
    let saved = db
        .lock()
        .unwrap()
        .get_workflow_run_by_id(&run.id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.status, RunExecutionState::Stopped);
    assert!(saved.finished_at.is_some());
}

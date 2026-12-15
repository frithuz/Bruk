use super::*;
use factory_workflows::machine::WorkId;
use tempfile::TempDir;

fn fixture() -> (TempDir, ProjectDatabase, WorkId) {
    let (temp, db) = database();
    let work = WorkId {
        run_id: "run".into(),
        path: "tests/check".parse().unwrap(),
        runtime_id: "runtime".into(),
        attempt: "opaque".into(),
    };
    db.conn.execute(
        "INSERT INTO workflow_artifact_attempts(project_id,run_id,invocation,attempt,issued,details)
         VALUES (1,?1,?2,?3,1,'{}')",
        params![work.run_id,work.path.to_string(),work.attempt],
    ).unwrap();
    (temp, db, work)
}

fn database() -> (TempDir, ProjectDatabase) {
    let temp = tempfile::tempdir().unwrap();
    let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    db.register_project("repo", repo, "main", "").unwrap();
    (temp, db)
}

fn capture(work: &WorkId) -> Capture<'_> {
    Capture {
        work,
        name: "report",
        media_type: "application/xml",
        schema_version: None,
        sensitive: false,
        bytes: b"<private/>",
        revision: None,
        snapshot_sha256: None,
    }
}

#[test]
fn upgrade_keeps_older_files_and_new_capture_flags_survive_restart() {
    let (temp, db, work) = fixture();
    let v = db.capture_artifact(1, capture(&work)).unwrap();
    db.conn
        .execute_batch(
            "ALTER TABLE workflow_artifacts DROP COLUMN sensitive;
         ALTER TABLE workflow_artifacts DROP COLUMN schema_version;
         PRAGMA user_version=16;",
        )
        .unwrap();
    drop(db);
    let open = || ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
    let db = open();
    let old = db.artifact_version(1, "run", &v).unwrap().unwrap();
    assert_eq!(old.schema_version, None);
    assert_eq!(db.read_artifact(1, "run", &v).unwrap(), b"<private/>");
    let flagged = db
        .capture_artifact(
            1,
            Capture {
                name: "restricted",
                sensitive: true,
                ..capture(&work)
            },
        )
        .unwrap();
    drop(db);
    assert!(
        open()
            .artifact_version(1, "run", &flagged)
            .unwrap()
            .unwrap()
            .sensitive
    );
}

#[test]
fn upgrade_preserves_projects_and_duplicate_completions_require_the_same_verified_version() {
    let (temp, db, work) = fixture();
    db.conn
        .execute_batch("DROP TABLE workflow_artifacts; PRAGMA user_version=13;")
        .unwrap();
    drop(db);
    let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
    assert_eq!(db.list_projects().unwrap()[0].name, "repo");
    let version = db.capture_artifact(1, capture(&work)).unwrap();
    assert_eq!(db.capture_artifact(1, capture(&work)).unwrap(), version);
    let different = Capture {
        bytes: b"other",
        ..capture(&work)
    };
    assert!(db.capture_artifact(1, different).is_err());
    let dir = db.artifacts_dir().unwrap();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(db.read_artifact(1, "run", &version).unwrap(), b"<private/>");
    assert!(db.read_artifact(2, "run", &version).is_err());
    assert!(db.read_artifact(1, "other", &version).is_err());
    let path = dir.join(&version);
    fs::remove_file(&path).unwrap();
    assert!(db.capture_artifact(1, capture(&work)).is_err());
    assert!(db.read_artifact(1, "run", &version).is_err());
    fs::write(&path, b"<changed/>").unwrap();
    assert!(db.read_artifact(1, "run", &version).is_err());
    assert!(db.capture_artifact(1, capture(&work)).is_err());
}

#[test]
fn restart_reclaims_only_uncommitted_files_and_leaves_complete_versions_alone() {
    let (temp, db, work) = fixture();
    let complete = db.capture_artifact(1, capture(&work)).unwrap();
    let dir = db.artifacts_dir().unwrap();
    let unrelated = dir.join(Uuid::new_v4().to_string());
    fs::write(&unrelated, "unrelated").unwrap();
    let active = Directory::open(&dir).unwrap();
    active.lock_for_access().unwrap();
    let partial = Uuid::new_v4().to_string();
    db.conn.execute(
        "INSERT INTO workflow_artifacts
            (version_id,project_id,run_id,invocation,attempt,name,media_type,byte_count,created_at_ms,sha256,ready)
         VALUES (?1,1,'run','tests/check','abandoned','report','application/xml',10,1,'incomplete',0)",
        [&partial]
    ).unwrap();
    // A concurrent opener cannot cancel a reservation before its first byte.
    drop(ProjectDatabase::open(temp.path().join("bruk.db")).unwrap());
    assert_eq!(
        db.conn
            .query_row(
                "SELECT ready FROM workflow_artifacts WHERE version_id=?1",
                [&partial],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    fs::write(dir.join(&partial), b"<pri").unwrap();
    assert!(db.artifact_version(1, "run", &partial).unwrap().is_none());
    drop(active);
    drop(db);
    let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
    assert!(!dir.join(partial).exists());
    assert_eq!(fs::read_to_string(unrelated).unwrap(), "unrelated");
    assert_eq!(
        db.read_artifact(1, "run", &complete).unwrap(),
        b"<private/>"
    );
    assert_eq!(
        db.conn
            .query_row("SELECT COUNT(*) FROM workflow_artifacts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn checkout_cannot_double_as_the_artifacts_directory() {
    let (_temp, db, work) = fixture();
    let dir = db.artifacts_dir().unwrap();
    fs::create_dir(&dir).unwrap();
    let project = db.register_project("output", &dir, "main", "").unwrap();
    assert!(db.capture_artifact(project.id, capture(&work)).is_err());
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}

#[test]
fn disk_full_and_silent_short_writes_leave_no_published_reference() {
    let (_temp, db, work) = fixture();
    let full = db
        .write_artifact(1, capture(&work), |file, bytes| {
            file.write_all(&bytes[..3])?;
            Err(io::Error::from(io::ErrorKind::StorageFull))
        })
        .unwrap_err();
    assert!(full.to_string().contains("disk space"));
    assert!(!full.to_string().contains("private"));
    let truncated = db.write_artifact(1, capture(&work), |file, bytes| file.write_all(&bytes[..2]));
    assert!(truncated.is_err());
    assert_eq!(
        fs::read_dir(db.artifacts_dir().unwrap()).unwrap().count(),
        0
    );
    assert_eq!(
        db.conn
            .query_row("SELECT COUNT(*) FROM workflow_artifacts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(db.capture_artifact(1, capture(&work)).is_ok());
}

#[cfg(unix)]
#[test]
fn a_link_cannot_redirect_profile_writes() {
    let (temp, db, work) = fixture();
    let target = temp.path().join("repo");
    std::os::unix::fs::symlink(&target, db.artifacts_dir().unwrap()).unwrap();
    assert!(db.capture_artifact(1, capture(&work)).is_err());
    assert_eq!(fs::read_dir(target).unwrap().count(), 0);
}

#[test]
fn capture_survives_a_lost_checkpoint_without_acknowledging_an_uncertain_attempt() {
    use crate::JournalStore;
    use factory_module_api::definitions::DefinitionBundle;
    use factory_workflow_runtime::{
        checkpoint::HostState,
        journal::{Destination, Evidence, Journal, OperationId, Phase, RecoveryAccess, Store},
        session::Session,
    };
    use factory_workflows::{
        catalog::Catalog,
        machine::{Event, Work},
        registry::Registry,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    struct Local;
    impl RecoveryAccess for Local {
        fn authorize(&self, _: &Session, _: &HostState) -> Result<(), String> {
            Ok(())
        }
        fn destination(&self, work: &Work) -> Result<Destination, String> {
            Destination::local(work)
        }
        fn lookup(
            &self,
            _: &Work,
            _: OperationId,
            _: &Destination,
        ) -> Result<Option<Evidence>, String> {
            unreachable!()
        }
    }
    let (temp, db) = database();
    let path = temp.path().join("bruk.db");
    let open = || ProjectDatabase::open(&path).unwrap();
    let definitions = DefinitionBundle::new().with_workflow("check", r#"
id: check
initial: run
states:
  run:
    invoke:
      id: check
      src: bruk.shell
      input:
        command: check
        artifacts: {outputs: {report: {path: report, media_type: application/xml}}}
      onDone: {target: read}
  read:
    invoke:
      id: read
      src: bruk.shell
      input:
        command: read
        artifacts:
          inputs:
            file: {from: steps.check.artifacts.report, path: copy, media_type: application/xml}
            optional: {from: steps.check.artifacts.report, path: extra, media_type: application/xml, required: false}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: composite/review
      input:
        artifacts:
          inputs: {file: {from: steps.check.artifacts.report, media_type: application/xml}}
      onError: {target: invalid}
  invalid: {type: final}
"#).with_composite("review", r#"
id: review
meta:
  bruk:
    artifacts:
      inputs: {file: {media_type: application/xml}}
initial: work
states:
  work:
    invoke: {id: work, src: bruk.shell, input: {command: review}}
"#);
    let catalog = Catalog::load(None, &definitions, &[], Registry::default());
    let live = &catalog.registry;
    let mut session =
        Session::start(catalog.freeze("check").unwrap(), live, "run", json!({}), 0).unwrap();
    let store = JournalStore::new(Arc::new(Mutex::new(db)), 1);
    let mut host = HostState::default();
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    let work = &session.execution.pending()[0];
    host.row(&work.id);
    let op = journal
        .dispatch(
            &session,
            &host,
            &work.id,
            Destination::local(work).unwrap(),
            &store,
            &[],
        )
        .unwrap();
    let first = work.id.clone();
    let version = store.capture_artifact(capture(&first)).unwrap();
    assert_eq!(version, store.capture_artifact(capture(&first)).unwrap());
    session
        .apply(Event::Completed(
            first.clone(),
            json!({"artifacts":{"report":version}}),
        ))
        .unwrap();
    // Abort after the journal row has been replaced, in the same transaction.
    open()
        .conn
        .execute_batch(
            "CREATE TRIGGER fail_checkpoint BEFORE UPDATE ON workflow_artifact_attempts
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();
    assert!(
        journal
            .commit(&session, &host, Phase::Running, &store, &[])
            .is_err()
    );
    drop(store);
    let db = open();
    db.conn
        .execute_batch("DROP TRIGGER fail_checkpoint")
        .unwrap();
    let attempts = db.artifact_attempts(1, "run").unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].outcome, ArtifactOutcome::Issued);
    assert!(attempts[0].outputs.is_empty());
    let mut journal = db.workflow_journal(1, "run").unwrap().unwrap();
    assert_eq!(journal.issued()[0].work, first);
    let store = Arc::new(JournalStore::new(Arc::new(Mutex::new(db)), 1));
    journal.recover(live, &Local, store.as_ref()).unwrap();
    assert!(journal.continue_run(live, &Local, store.as_ref()).is_err());
    let fresh = journal
        .confirm_retry(op, live, &Local, store.as_ref())
        .unwrap();
    let session = journal.continue_run(live, &Local, store.as_ref()).unwrap();
    assert_ne!(fresh.attempt, first.attempt);
    assert!(
        store
            .capture_artifact(Capture {
                name: "late",
                ..capture(&first)
            })
            .is_err()
    );
    let work = &session.execution.pending()[0];
    let mut host = journal.checkpoint().host().clone();
    journal
        .dispatch(
            &session,
            &host,
            &fresh,
            Destination::local(work).unwrap(),
            store.as_ref(),
            &[],
        )
        .unwrap();
    let second = store
        .capture_artifact(Capture {
            bytes: b"<retry/>",
            ..capture(&fresh)
        })
        .unwrap();
    journal.undispatched(&fresh);
    host.buffered
        .push((fresh.clone(), Ok(json!({"artifacts":{"report":second}}))));
    journal
        .commit(&session, &host, Phase::Paused, store.as_ref(), &[])
        .unwrap();
    let mut journal = open().workflow_journal(1, "run").unwrap().unwrap();
    let mut session = journal.checkpoint().restore(live).unwrap();
    let mut host = journal.checkpoint().host().clone();
    let (worker, result) = host.buffered.pop().unwrap();
    for invalid in [json!({}), json!({"artifacts":{"report":version}})] {
        assert!(matches!(
            session
                .execution
                .replay_result(worker.clone(), Ok(invalid), store.as_ref()),
            Event::Failed(..)
        ));
    }
    let event = session
        .execution
        .replay_result(worker, result, store.as_ref());
    session.apply(event).unwrap();
    journal
        .commit(&session, &host, Phase::Running, store.as_ref(), &[])
        .unwrap();
    let db = open();
    let attempts = db.artifact_attempts(1, "run").unwrap();
    assert_eq!(attempts[0].outcome, ArtifactOutcome::Canceled);
    assert!(attempts[0].row.is_some());
    assert_eq!(attempts[0].row, attempts[1].row);
    assert_eq!(attempts[1].outputs["report"], second);
    assert_eq!(db.read_artifact(1, "run", &version).unwrap(), b"<private/>");
    let mut journal = db.workflow_journal(1, "run").unwrap().unwrap();
    let mut replay = journal.checkpoint().restore(live).unwrap().execution;
    replay.bind_artifact_store(store.clone());
    assert_eq!(replay.pending(), session.execution.pending());
    let consumer = replay.pending()[0].clone();
    assert_eq!(consumer.input["artifact_versions"]["file"], second);
    assert_eq!(
        replay.read_input(&consumer.id, "file").unwrap().unwrap(),
        b"<retry/>"
    );
    replay
        .supplied_artifacts(&consumer.id, &["file".into(), "optional".into()])
        .unwrap();
    assert!(
        replay
            .supplied_artifacts(&consumer.id, &["file".into()])
            .is_err()
    );
    let pinned = db.artifacts_dir().unwrap().join(&second);
    fs::remove_file(&pinned).unwrap();
    assert!(replay.read_input(&consumer.id, "file").is_err());
    assert!(replay.read_input(&consumer.id, "optional").is_err());
    fs::write(&pinned, b"<wrong/>").unwrap();
    assert!(replay.read_input(&consumer.id, "file").is_err());

    // Continuing a buffered completion can enter a composite immediately,
    // before the runner has a chance to attach the profile's file store.
    host.buffered.push((consumer.id, Ok(json!({}))));
    session.execution = replay;
    journal
        .commit(&session, &host, Phase::Running, store.as_ref(), &[])
        .unwrap();
    journal.recover(live, &Local, store.as_ref()).unwrap();
    let continued = journal.continue_run(live, &Local, store.as_ref()).unwrap();
    assert_eq!(continued.execution.value(), "invalid");
    assert_eq!(
        db.artifact_attempts(1, "run")
            .unwrap()
            .last()
            .unwrap()
            .outcome,
        ArtifactOutcome::Failed
    );
}

mod retention;

#[test]
fn full_archive_queue_stays_bounded_and_never_fails_local_capture() {
    let (_temp, mut db, work) = fixture();
    let (tx, _rx) = std::sync::mpsc::sync_channel(1);
    let recipient = |n| ArtifactRecipient {
        module: format!("test.archive{n}"),
        grant: Uuid::new_v4().to_string(),
        binding: Uuid::new_v4().simple().to_string(),
        destination: Some("example".into()),
        contents: true,
    };
    db.on_artifact_ready(
        move |_, _| (0..=MAX_PENDING_ARTIFACTS).map(recipient).collect(),
        |_| {},
        tx,
    );
    let first = db.capture_artifact(1, capture(&work)).unwrap();
    let second = db
        .capture_artifact(
            1,
            Capture {
                name: "other",
                ..capture(&work)
            },
        )
        .unwrap();
    assert_eq!(db.read_artifact(1, "run", &second).unwrap(), b"<private/>");
    assert!(db.queue_artifact(&second, &recipient(0), false).is_err());
    let rows = db.pending_artifact_transfers().unwrap();
    assert_eq!(rows.len(), MAX_PENDING_ARTIFACTS);
    assert!(rows.iter().all(|t| t.version == first));
    assert_eq!(
        db.queue_artifact(&first, &rows[0].recipient, false)
            .unwrap(),
        ArtifactProgress::Queued
    );
    assert!(
        db.finish_artifact_transfer(&rows[0], ArtifactProgress::Cancelled, 0)
            .unwrap()
    );
    assert_eq!(
        db.queue_artifact(&second, &recipient(0), false).unwrap(),
        ArtifactProgress::Queued
    );
    assert_eq!(
        db.pending_artifact_transfers().unwrap().len(),
        MAX_PENDING_ARTIFACTS
    );
}

#[test]
fn uncertain_deliveries_survive_upgrade_and_cancelling_a_reviewed_retry() {
    let (temp, mut db, work) = fixture();
    let listen = |db: &mut ProjectDatabase| {
        let (wake, _rx) = std::sync::mpsc::sync_channel(1);
        db.on_artifact_ready(|_, _| vec![], |_| {}, wake);
    };
    listen(&mut db);
    let version = db.capture_artifact(1, capture(&work)).unwrap();
    let recipient = ArtifactRecipient {
        module: "test.archive".into(),
        grant: Uuid::new_v4().to_string(),
        binding: Uuid::new_v4().simple().to_string(),
        destination: Some("sample".into()),
        contents: true,
    };
    db.queue_artifact(&version, &recipient, false).unwrap();
    let original = db.pending_artifact_transfers().unwrap().remove(0);
    db.conn.execute_batch(
        "UPDATE workflow_artifact_transfers SET progress='unknown', attempts=1, receipt_key='key';
         ALTER TABLE workflow_artifact_transfers DROP COLUMN previous_outcome;
         ALTER TABLE workflow_artifact_transfers DROP COLUMN retry_revision;
         PRAGMA user_version=18;",
    ).unwrap();
    drop(db);
    let reopen = || ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
    let mut db = reopen();
    listen(&mut db);
    let uncertain = db.artifact_transfers(1).unwrap().remove(0);
    assert_eq!(uncertain.id, original.id);
    assert!(db.retry_artifact_transfer(&uncertain, false).is_err());
    db.retry_artifact_transfer(&uncertain, true).unwrap();
    drop(db);
    let mut db = reopen();
    listen(&mut db);
    let queued = db.pending_artifact_transfers().unwrap().remove(0);
    assert_eq!(queued.previous_outcome, Some(ArtifactProgress::Unknown));
    assert!(
        db.finish_artifact_transfer(&queued, ArtifactProgress::Cancelled, 0)
            .unwrap()
    );
    let latest = db.artifact_transfers(1).unwrap().remove(0);
    assert_eq!(latest.progress, ArtifactProgress::Unknown);
    assert!(db.retry_artifact_transfer(&latest, false).is_err());
    // A second open window cannot reuse its earlier consent after the
    // cancellation restored the same outcome and attempt count.
    assert!(db.retry_artifact_transfer(&uncertain, true).is_err());
    db.retry_artifact_transfer(&latest, true).unwrap();
    assert!(
        !db.finish_artifact_transfer(&queued, ArtifactProgress::Cancelled, 0)
            .unwrap()
    );
    assert!(
        db.begin_artifact_transfer(&queued, "sample", "key", 100, || {})
            .is_err()
    );
    let current = db.pending_artifact_transfers().unwrap().remove(0);
    assert_eq!(
        db.begin_artifact_transfer(&current, "sample", "key", 100, || {})
            .unwrap(),
        ArtifactProgress::Sending
    );
}

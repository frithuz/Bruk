use super::*;
use factory_config::{AppPreferences, profile::Launch};
use factory_workflows::RunExecutionState as State;

const DAY: i64 = 86_400;
const FINISHED: i64 = 2_000_000_000;
const DUE: i64 = FINISHED + 90 * DAY;

fn complete(db: &ProjectDatabase, work: &WorkId) -> String {
    let version = db.capture_artifact(1, capture(work)).unwrap();
    db.conn.execute(
        "INSERT INTO workflow_runs(id, project_id, project_name, workflow_id, workflow_name, run_number,
             status, provider, view_json, started_at, finished_at)
         VALUES ('run',1,'repo','workflow','workflow',8,?1,'local','{}',?2,?3)",
        params![serde_json::to_string(&State::Succeeded).unwrap(), FINISHED-120*DAY, FINISHED],
    ).unwrap();
    db.conn
        .execute(
            "UPDATE workflow_artifacts SET created_at_ms=?1",
            [(FINISHED - 119 * DAY) * 1000],
        )
        .unwrap();
    version
}

#[test]
fn upgrading_a_catalog_preserves_its_versions_until_the_completion_cutoff() {
    let (temp, db, work) = fixture();
    let version = complete(&db, &work);
    let before = db.artifact_versions(1, "run").unwrap();
    db.conn
        .execute_batch(
            "DROP TABLE workflow_artifact_deletions;
             ALTER TABLE workflow_artifacts DROP COLUMN expired_at;
             PRAGMA user_version=15;",
        )
        .unwrap();
    drop(db);
    let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
    assert_eq!(db.artifact_versions(1, "run").unwrap(), before);
    assert_eq!(db.sweep_artifacts(DUE - 1).unwrap(), 0);
    assert_eq!(db.read_artifact(1, "run", &version).unwrap(), b"<private/>");
    assert_eq!(db.sweep_artifacts(DUE).unwrap(), 1);
}

#[test]
fn a_copied_database_defers_interrupted_deletions_until_confirmed() {
    let (temp, db, work) = fixture();
    let version = complete(&db, &work);
    db.check_database_path_change().unwrap();
    let directory = Directory::open(&db.artifacts_dir().unwrap()).unwrap();
    directory.lock_for_access().unwrap();
    db.delete_project(1).unwrap();
    let copy = temp.path().join("copy");
    fs::create_dir_all(copy.join("artifacts")).unwrap();
    let original = db.artifacts_dir().unwrap().join(&version);
    let file = copy.join("artifacts").join(&version);
    fs::copy(&original, &file).unwrap();
    let path = copy.join("bruk.db");
    db.conn
        .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
    let copied = ProjectDatabase::open(&path).unwrap();
    assert!(file.exists());
    assert!(copied.sweep_artifacts(DUE).is_err());
    assert!(file.exists());
    copied.confirm_database_cloned().unwrap();
    copied.sweep_artifacts(DUE).unwrap();
    assert!(!file.exists());
    assert!(original.exists());
}

#[cfg(unix)]
#[test]
fn project_cleanup_leaves_a_replacement_link_and_its_target_alone() {
    let (temp, db, work) = fixture();
    let version = complete(&db, &work);
    let slot = db.artifacts_dir().unwrap().join(version);
    let target = temp.path().join("repo").join("mine");
    fs::rename(&slot, &target).unwrap();
    std::os::unix::fs::symlink(&target, &slot).unwrap();
    assert_eq!(db.sweep_artifacts(DUE).unwrap(), 0);
    db.delete_project(1).unwrap();
    assert!(slot.is_symlink());
    assert_eq!(fs::read(target).unwrap(), b"<private/>");
}

#[test]
fn ninety_days_from_completion_including_early_versions_and_a_queued_export() {
    let (temp, db, work) = fixture();
    let version = complete(&db, &work);
    let mut queued = db.artifact_version(1, "run", &version).unwrap().unwrap();
    assert_eq!(db.sweep_artifacts(DUE - 1).unwrap(), 0);
    assert_eq!(db.read_artifact(1, "run", &version).unwrap(), b"<private/>");
    let preview = db.artifact_usage(DUE).unwrap();
    assert_eq!(preview.affected.len(), 1);
    assert_eq!(preview.affected[0].version_id, version);
    assert_eq!(preview.affected[0].run_number, 8);
    assert_eq!(
        (preview.versions, preview.bytes, preview.savings()),
        (1, 10, 10)
    );
    assert_eq!(db.sweep_artifacts(DUE).unwrap(), 1);
    assert_eq!(db.sweep_artifacts(DUE).unwrap(), 0);
    assert!(!db.artifacts_dir().unwrap().join(&version).exists());
    drop(db);
    let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
    // Even a matching file restored under a retired ID cannot revive it.
    let restored = db.artifacts_dir().unwrap().join(&version);
    fs::write(&restored, b"<private/>").unwrap();
    assert!(matches!(
        db.verified_artifact(&queued),
        Err(Artifact("Local file expired"))
    ));
    assert!(matches!(
        db.read_artifact(1, "run", &version),
        Err(Artifact("Local file expired"))
    ));
    queued.expired_at = Some(DUE);
    assert_eq!(db.artifact_versions(1, "run").unwrap(), vec![queued]);
    assert_eq!(db.artifact_usage(DUE).unwrap().versions, 0);
    assert!(db.delete_project(1).unwrap());
    assert!(restored.is_file());
}

#[test]
fn manual_cleanup_rechecks_policy_and_respects_the_reader_lock() {
    let (_temp, db, work) = fixture();
    let version = complete(&db, &work);
    let mut prefs = AppPreferences::empty();
    prefs.advanced.log_retention_days = 365;
    prefs.advanced.artifact_retention.days = 2;
    db.save_preferences(&prefs).unwrap();
    let due = FINISHED + 2 * DAY;
    assert_eq!(db.sweep_artifacts(due - 1).unwrap(), 0);
    let plan = db.artifact_usage(due).unwrap();
    assert_eq!(plan.affected.len(), 1);
    prefs.advanced.artifact_retention.keep_forever = true;
    prefs.advanced.log_retention_days = 7;
    db.save_preferences(&prefs).unwrap();
    assert!(db.clean_artifacts(due, &plan).is_err());
    assert_eq!(db.sweep_artifacts(due + DAY * 1000).unwrap(), 0);
    prefs.advanced.artifact_retention.keep_forever = false;
    db.save_preferences(&prefs).unwrap();
    let reader = Directory::open(&db.artifacts_dir().unwrap()).unwrap();
    reader.lock_for_access().unwrap();
    assert!(db.clean_artifacts(due, &plan).is_err());
    assert!(db.delete_artifacts_for_reset().is_err());
    let bytes = db.read_artifact(1, "run", &version).unwrap();
    drop(reader);
    assert_eq!(db.clean_artifacts(due, &plan).unwrap(), 1);
    assert_eq!(bytes, b"<private/>");
    assert!(db.read_artifact(1, "run", &version).is_err());
}

#[test]
fn stale_finished_dates_do_not_expose_active_held_or_recoverable_versions() {
    let (_temp, db, work) = fixture();
    let version = complete(&db, &work);
    let old = db.artifact_usage(DUE).unwrap();
    for state in [
        State::Running,
        State::NeedsApproval,
        State::Interrupted,
        State::Frozen,
        State::Paused,
    ] {
        db.conn
            .execute(
                "UPDATE workflow_runs SET status=?1",
                [serde_json::to_string(&state).unwrap()],
            )
            .unwrap();
        assert!(db.clean_artifacts(DUE, &old).is_err());
        assert_eq!(db.sweep_artifacts(DUE).unwrap(), 0);
    }
    db.conn
        .execute(
            "UPDATE workflow_runs SET status=?1,hold_json='{}'",
            [serde_json::to_string(&State::Failed).unwrap()],
        )
        .unwrap();
    assert_eq!(db.sweep_artifacts(DUE).unwrap(), 0);
    db.conn
        .execute_batch(
            "UPDATE workflow_runs SET hold_json=NULL;
        INSERT INTO workflow_journals VALUES ('run',1,1,0,'unreadable');",
        )
        .unwrap();
    assert_eq!(db.sweep_artifacts(DUE).unwrap(), 0);
    db.conn
        .execute(
            "UPDATE workflow_journals SET terminal=1,state_json=?1",
            [r#"{"checkpoint":{"state":{"retry":{}}}}"#],
        )
        .unwrap();
    assert_eq!(db.sweep_artifacts(DUE).unwrap(), 0);
    assert!(db.read_artifact(1, "run", &version).is_ok());
    db.conn
        .execute(
            "UPDATE workflow_journals SET state_json=?1",
            [r#"{"checkpoint":{"state":{"retry":null}}}"#],
        )
        .unwrap();
    assert_eq!(db.sweep_artifacts(DUE).unwrap(), 1);
}

#[test]
fn missing_versions_are_not_savings_and_interrupted_unlinks_resume_on_open() {
    for removed in [false, true] {
        let (temp, db, work) = fixture();
        let version = complete(&db, &work);
        let file = db.artifacts_dir().unwrap().join(&version);
        fs::remove_file(&file).unwrap();
        let usage = db.artifact_usage(DUE).unwrap();
        assert_eq!((usage.missing, usage.bytes, usage.savings()), (1, 0, 0));
        assert!(matches!(
            db.read_artifact(1, "run", &version),
            Err(Artifact("Required artifact is missing"))
        ));
        if !removed {
            fs::write(&file, b"<private/>").unwrap();
        }
        db.conn
            .execute_batch(
                "BEGIN;
            INSERT INTO workflow_artifact_deletions SELECT version_id FROM workflow_artifacts;
            UPDATE workflow_artifacts SET expired_at=123;
            COMMIT;",
            )
            .unwrap();
        drop(db);
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        assert!(!file.exists());
        assert_eq!(
            db.artifact_versions(1, "run").unwrap()[0].expired_at,
            Some(123)
        );
        assert_eq!(
            db.conn
                .query_row(
                    "SELECT count(*) FROM workflow_artifact_deletions",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }
}

#[test]
fn project_removal_and_full_reset_only_unlink_catalogued_files_in_their_dev_profile() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repository");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("file"), b"mine").unwrap();
    let make = |name| {
        let launch = Launch::isolated_dev(temp.path(), Some(name)).unwrap();
        let db = ProjectDatabase::open_profile(launch.profile().unwrap()).unwrap();
        let mut files = Vec::new();
        for project in 1..=2 {
            let root = repo.join(project.to_string());
            fs::create_dir_all(&root).unwrap();
            db.register_project(&format!("p{project}"), &root, "main", "")
                .unwrap();
            let work = WorkId {
                run_id: format!("run{project}"),
                path: "test".parse().unwrap(),
                runtime_id: "runtime".into(),
                attempt: "test".into(),
            };
            db.conn.execute("INSERT INTO workflow_artifact_attempts(project_id,run_id,invocation,attempt,issued,details)
                 VALUES (?1,?2,'test','test',1,'{}')", params![project as i64,work.run_id]).unwrap();
            files.push(
                db.artifacts_dir()
                    .unwrap()
                    .join(db.capture_artifact(project, capture(&work)).unwrap()),
            );
        }
        (db, files)
    };
    let (db, files) = make("first");
    let (_other, elsewhere) = make("second");
    let copy = db.artifacts_dir().unwrap().join(Uuid::new_v4().to_string());
    fs::copy(&files[0], &copy).unwrap();
    let reader = Directory::open(&db.artifacts_dir().unwrap()).unwrap();
    reader.lock_for_access().unwrap();
    db.delete_project(1).unwrap();
    assert!(files[0].exists());
    drop(reader);
    let db = ProjectDatabase::open_profile(db.profile().unwrap()).unwrap();
    assert!(!files[0].exists());
    assert!(files[1].exists());
    db.delete_artifacts_for_reset().unwrap();
    assert!(!files[1].exists());
    assert!(elsewhere.iter().all(|p| p.is_file()));
    assert_eq!(fs::read(copy).unwrap(), b"<private/>");
    assert_eq!(fs::read(repo.join("file")).unwrap(), b"mine");
}

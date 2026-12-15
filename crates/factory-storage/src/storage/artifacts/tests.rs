use super::*;
use factory_workflows::machine::WorkId;
use tempfile::TempDir;

fn fixture() -> (TempDir, ProjectDatabase, WorkId) {
    let temp = tempfile::tempdir().unwrap();
    let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    db.register_project("repo", repo, "main", "").unwrap();
    let work = WorkId {
        run_id: "run".into(),
        path: "tests/check".parse().unwrap(),
        runtime_id: "runtime".into(),
        attempt: "opaque".into(),
    };
    (temp, db, work)
}

fn capture(work: &WorkId) -> Capture<'_> {
    Capture {
        work,
        name: "report",
        media_type: "application/xml",
        bytes: b"<private/>",
        revision: None,
        snapshot_sha256: None,
    }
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
    active.lock_for_capture().unwrap();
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

use super::super::{Catalog, Choice, File};
use super::*;
use factory_config::BrukHome;
use factory_secrets::HandledSecrets;
use factory_storage::ProjectDatabase;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
};
use tempfile::{TempDir, tempdir};
use uuid::Uuid;

fn fixture() -> (TempDir, Catalog, Connection) {
    let home = tempdir().unwrap();
    let path = home.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    db.register_project("private", home.path().join("repo"), "main", "")
        .unwrap();
    let sql = Connection::open(&path).unwrap();
    let dir = BrukHome::with_database_path(&path).artifacts_dir();
    fs::create_dir(&dir).unwrap();
    let db = Arc::new(Mutex::new(db));
    let mut choices = vec![];
    for (i, bytes) in [
        b"{\"v\":1}".as_slice(),
        b"\xffprivate-token\x00",
        b"failed",
        b"retry",
        b"unselected",
    ]
    .iter()
    .enumerate()
    {
        let version = Uuid::new_v4().to_string();
        sql.execute(
            "INSERT INTO workflow_artifacts
                (version_id,project_id,run_id,invocation,attempt,name,media_type,
                 byte_count,created_at_ms,sha256,ready,schema_version)
             VALUES(?1,1,'private-run','private/step',?2,'private-output',?3,?4,1,?5,1,?6)",
            params![
                version,
                format!("private-attempt-{i}"),
                if i == 0 {
                    "application/json"
                } else {
                    "application/octet-stream"
                },
                bytes.len() as i64,
                sha256(bytes),
                (i == 0).then_some(7)
            ],
        )
        .unwrap();
        fs::write(dir.join(&version), bytes).unwrap();
        let record = db
            .lock()
            .unwrap()
            .artifact_version(1, "private-run", &version)
            .unwrap()
            .unwrap();
        choices.push(Choice {
            title: "private".into(),
            file: File {
                db: db.clone(),
                record,
                previous: None,
            },
        });
    }
    let review = json!({
        "invocation":"private-review", "attempt":"a2bcff44-ed4a-4145-97d2-902ea98de24d",
        "started_ms":0, "scope":{"lanes":[],"inputs":{"plan":choices[0].file.version()}},
        "outcome":"Completed","failed_step":false,"outputs":{},
        "review":{"gate_id":"private-gate","required":{"plan":true},"choice":"private-choice"}
    });
    sql.execute(
        "INSERT INTO workflow_artifact_attempts(project_id, run_id, invocation, attempt, issued, details)
         VALUES(1, 'private-run', 'private-review', 'a2bcff44-ed4a-4145-97d2-902ea98de24d', 0, ?1)",
        [review.to_string()],
    ).unwrap();
    let catalog = Catalog {
        project: "private".into(),
        choices,
        project_ref: sha256("project"),
        db,
    };
    (home, catalog, sql)
}

#[test]
fn scope_and_disposition_survive_cleanup_between_preview_and_save() {
    let (home, catalog, sql) = fixture();
    let secrets = HandledSecrets::new();
    secrets.add("token", &secrecy::SecretString::from("private-token"));
    let plan = catalog.prepare((0..4).collect(), true, secrets).unwrap();
    assert!(plan.items[1].summary().contains("sensitive"));
    let expired = catalog.choices[2].file.version();
    sql.execute(
        "UPDATE workflow_artifacts SET expired_at=2 WHERE version_id=?1",
        [expired],
    )
    .unwrap();
    let missing = catalog.choices[3].file.version();
    fs::remove_file(BrukHome::at(home.path()).artifacts_dir().join(missing)).unwrap();
    let out = tempdir().unwrap();
    plan.save(out.path(), &AtomicBool::new(false)).unwrap();
    let package = fs::read_dir(out.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let manifest = fs::read_to_string(package.join("manifest.jsonl")).unwrap();
    for private in [
        "private",
        "unselected",
        "note",
        "cost",
        "timeline",
        "metadata",
        "transcript",
        "machine",
        catalog.choices[4].file.version(),
    ] {
        assert!(!manifest.contains(private));
    }
    let rows = manifest
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["schema_version"], 7);
    assert_eq!(rows[0]["media_type"], "application/json");
    assert_eq!(
        rows[0]["review_refs"],
        json!(["a2bcff44-ed4a-4145-97d2-902ea98de24d"])
    );
    assert_eq!(rows[0]["representation"], "original");
    for (row, state) in rows
        .iter()
        .zip(["exported", "omitted", "expired", "unavailable"])
    {
        assert_eq!(row["availability"], state);
        if state != "exported" {
            assert!(row["file"].is_null());
            assert_eq!(row["review_refs"], json!([]));
        }
    }
    assert_eq!(fs::read_dir(package).unwrap().count(), 4);
}

#[test]
fn cancellation_full_disk_and_corrupt_copy_leave_no_finished_export() {
    let (_home, catalog, _sql) = fixture();
    let plan = catalog
        .prepare([0].into(), true, HandledSecrets::new())
        .unwrap();
    let out = tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    for failure in ["full", "corrupt", "manifest.jsonl", "COMPLETE", "cancel"] {
        let result = plan.write_package(out.path(), &cancel, |dir, name, bytes| {
            if failure == name {
                return write(dir, name, b"corrupt");
            }
            if name.ends_with(".bin") {
                assert!(dir.local_size("INCOMPLETE")?.is_some());
                assert!(dir.local_size("COMPLETE")?.is_none());
                match failure {
                    "full" => return Err(io::ErrorKind::StorageFull.into()),
                    "corrupt" => return write(dir, name, b"{\"v\":2}"),
                    "cancel" => cancel.store(true, Ordering::Release),
                    _ => (),
                }
            }
            write(dir, name, bytes)
        });
        let error = result.unwrap_err();
        assert!(match failure {
            "full" => error.contains("Insufficient disk space"),
            "corrupt" | "manifest.jsonl" | "COMPLETE" => error.contains("verify"),
            _ => error == CANCELED,
        });
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
    }
}

#[test]
fn inventory_never_includes_bytes_even_if_a_source_reappears() {
    let (home, catalog, _sql) = fixture();
    let path = BrukHome::at(home.path())
        .artifacts_dir()
        .join(catalog.choices[0].file.version());
    let original = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let plan = catalog
        .prepare([0, 1].into(), false, HandledSecrets::new())
        .unwrap();
    fs::write(path, original).unwrap();
    let out = tempdir().unwrap();
    plan.save(out.path(), &AtomicBool::new(false)).unwrap();
    let package = fs::read_dir(out.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let manifest = fs::read_to_string(package.join("manifest.jsonl")).unwrap();
    assert!(manifest.contains("unavailable") && manifest.contains("omitted"));
    assert_eq!(fs::read_dir(package).unwrap().count(), 3);
}

#[cfg(unix)]
#[test]
fn folder_replacement_neither_redirects_writes_nor_deletes_unrelated_files() {
    let (_home, catalog, _sql) = fixture();
    let plan = catalog
        .prepare([0].into(), true, HandledSecrets::new())
        .unwrap();
    let out = tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let alias = out.path().join("alias");
    std::os::unix::fs::symlink(out.path(), &alias).unwrap();
    assert!(plan.save(&alias, &cancel).is_err());
    fs::remove_file(alias).unwrap();

    let moved = out.path().join("moved");
    let result = plan.write_package(out.path(), &cancel, |dir, name, bytes| {
        if name.ends_with(".bin") {
            let path = fs::read_dir(out.path())?.next().unwrap()?.path();
            fs::rename(&path, &moved)?;
            fs::create_dir(&path)?;
            fs::write(path.join("keep"), "unrelated")?;
            fs::write(moved.join("keep"), "unrelated")?;
        }
        write(dir, name, bytes)
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 2);
    for entry in fs::read_dir(out.path()).unwrap() {
        let path = entry.unwrap().path();
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
        assert_eq!(fs::read(path.join("keep")).unwrap(), b"unrelated");
    }
}

#[test]
fn capture_flags_and_credentials_learned_after_preview_both_prevent_export() {
    let (_home, mut catalog, _sql) = fixture();
    catalog.choices[0].file.record.sensitive = true;
    let secrets = HandledSecrets::new();
    let plan = catalog
        .prepare([0, 1].into(), true, secrets.clone())
        .unwrap();
    assert!(plan.items[0].summary().contains("sensitive"));
    assert!(plan.items[1].summary().contains("Include original"));
    secrets.add("token", &secrecy::SecretString::from("private-token"));
    let out = tempdir().unwrap();
    plan.save(out.path(), &AtomicBool::new(false)).unwrap();
    let path = fs::read_dir(out.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read_dir(&path).unwrap().count(), 3);
    for line in fs::read_to_string(path.join("manifest.jsonl"))
        .unwrap()
        .lines()
    {
        let record = serde_json::from_str::<Value>(line).unwrap();
        assert_eq!(record["availability"], "omitted");
        assert!(record["media_type"].is_null() && record["file"].is_null());
    }
}
